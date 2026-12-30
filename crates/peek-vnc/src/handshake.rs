//! RFB protocol version negotiation, security and initialisation (RFC 6143 §7.1–7.3).

use crate::io::{Msg, Reader};
use crate::tls;
use anyhow::{Context, bail};
use peek_core::{AuthError, Credentials, SessionStats};
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, ReadHalf, WriteHalf};

pub const SEC_NONE: u8 = 1;
pub const SEC_VNC: u8 = 2;
pub const SEC_VENCRYPT: u8 = 19;

// VeNCrypt's own list. Those without a certificate (257 to 259) use anonymous
// key exchange, which anyone in between can pose as, and TLS 1.3 dropped.
const X509_NONE: u32 = 260;
const X509_VNC: u32 = 261;
const X509_PLAIN: u32 = 262;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Version {
    V3_3,
    V3_7,
    V3_8,
}

impl Version {
    fn banner(self) -> &'static [u8; 12] {
        match self {
            Version::V3_3 => b"RFB 003.003\n",
            Version::V3_7 => b"RFB 003.007\n",
            Version::V3_8 => b"RFB 003.008\n",
        }
    }
}

pub fn parse_version(b: &[u8; 12]) -> anyhow::Result<Version> {
    let s = std::str::from_utf8(b).context("server banner is not text")?;
    if !s.starts_with("RFB ") || s.as_bytes()[7] != b'.' {
        bail!("not a VNC server (banner {s:?})");
    }
    let major: u32 = s[4..7].parse().context("bad major version")?;
    let minor: u32 = s[8..11].parse().context("bad minor version")?;
    Ok(match (major, minor) {
        (3, 0..=6) => Version::V3_3,
        (3, 7) => Version::V3_7,
        // 3.8, Apple's 3.889, RealVNC 4.x/5.x all speak 3.8 to us.
        _ if major >= 3 => Version::V3_8,
        _ => bail!("unsupported RFB version {major}.{minor}"),
    })
}

#[derive(Clone, Debug)]
pub struct ServerInit {
    pub width: u16,
    pub height: u16,
    pub name: String,
}

/// VNC authentication: DES-encrypt the 16-byte challenge with the password
/// (max 8 bytes, each byte's bits mirrored) as key.
pub fn vnc_auth_response(challenge: &[u8; 16], password: &[u8]) -> [u8; 16] {
    use des::Des;
    use des::cipher::{BlockCipherEncrypt, KeyInit};

    let mut key = [0u8; 8];
    for (k, b) in key.iter_mut().zip(password) {
        *k = b.reverse_bits();
    }
    let cipher = Des::new_from_slice(&key).expect("8-byte key");
    let mut out = *challenge;
    for chunk in out.as_chunks_mut::<8>().0 {
        let mut block = des::cipher::Block::<Des>::from(*chunk);
        cipher.encrypt_block(&mut block);
        chunk.copy_from_slice(&block);
    }
    out
}

async fn read_reason<R: AsyncRead + Unpin>(r: &mut Reader<R>) -> String {
    match r.u32().await {
        Ok(n) if n < 64 * 1024 => match r.vec(n as usize).await {
            Ok(v) => String::from_utf8_lossy(&v).into_owned(),
            Err(_) => "connection closed".into(),
        },
        _ => "connection closed".into(),
    }
}

pub trait Stream: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Stream for T {}

/// The connection after sign-in, encrypted or not.
pub type Conn = Box<dyn Stream>;

pub struct SignIn<'a> {
    pub host: &'a str,
    pub credentials: &'a Credentials,
    /// The certificate fingerprint this server had last time.
    pub known_identity: Option<&'a str>,
    /// Encrypt when the server offers it.
    pub encrypt: bool,
    pub shared: bool,
    pub stats: Option<Arc<SessionStats>>,
}

/// The server can encrypt, but only in ways Peek does not. It may still offer
/// another way to sign in, on a new connection.
#[derive(Debug, thiserror::Error)]
#[error("the server only offers encryption without a certificate, which Peek does not support")]
pub struct NoCertificate;

/// How to prove who we are.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Proof {
    None,
    Vnc,
    Plain,
}

pub struct SignedIn {
    pub reader: Reader<ReadHalf<Conn>>,
    pub writer: WriteHalf<Conn>,
    pub init: ServerInit,
    pub encrypted: bool,
}

/// Sign in. `identity` hears the certificate's fingerprint, before anything
/// secret is sent.
pub async fn handshake(stream: Conn, how: &SignIn<'_>, identity: impl Fn(String)) -> anyhow::Result<SignedIn> {
    let password = how.credentials.password.as_deref().filter(|p| !p.is_empty());
    let (rh, mut w) = tokio::io::split(stream);
    let mut r = Reader::new(rh, how.stats.clone());

    let mut banner = [0u8; 12];
    r.exact(&mut banner).await.context("reading server version")?;
    let version = parse_version(&banner)?;
    w.write_all(version.banner()).await?;

    // Security type selection.
    let sec = if version == Version::V3_3 {
        let t = r.u32().await?;
        if t == 0 {
            bail!("server refused connection: {}", read_reason(&mut r).await);
        }
        u8::try_from(t).context("bad security type")?
    } else {
        let n = r.u8().await?;
        if n == 0 {
            bail!("server refused connection: {}", read_reason(&mut r).await);
        }
        let types = r.vec(n as usize).await?;
        let pick = if types.contains(&SEC_NONE) && password.is_none() {
            SEC_NONE
        } else if how.encrypt && types.contains(&SEC_VENCRYPT) {
            SEC_VENCRYPT
        } else if types.contains(&SEC_VNC) {
            SEC_VNC
        } else if types.contains(&SEC_NONE) {
            SEC_NONE
        } else if types.contains(&SEC_VENCRYPT) {
            bail!(NoCertificate);
        } else {
            bail!("server requires an authentication method Peek does not support yet (offered: {types:?})");
        };
        w.write_all(&[pick]).await?;
        pick
    };

    let encrypted = sec == SEC_VENCRYPT;
    let proof = match sec {
        SEC_NONE => Proof::None,
        SEC_VNC => Proof::Vnc,
        SEC_VENCRYPT => {
            let proof = choose_encryption(&mut r, &mut w, how.credentials).await?;
            let plain = r.into_inner()?.unsplit(w);
            let (stream, fingerprint) = tls::connect(plain, how.host).await?;
            let changed = how.known_identity.is_some_and(|known| known != fingerprint);
            identity(fingerprint);
            if changed {
                bail!("the certificate of this server changed; your password was not sent");
            }
            let (rh, wh) = tokio::io::split(Box::new(stream) as Conn);
            r = Reader::new(rh, how.stats.clone());
            w = wh;
            proof
        }
        other => bail!("unsupported security type {other}"),
    };

    match proof {
        Proof::None => {}
        Proof::Vnc => {
            let Some(pw) = password else {
                bail!(AuthError::PasswordRequired);
            };
            let mut challenge = [0u8; 16];
            r.exact(&mut challenge).await?;
            w.write_all(&vnc_auth_response(&challenge, pw.as_bytes())).await?;
        }
        Proof::Plain => {
            let user = how.credentials.username.as_deref().unwrap_or_default().as_bytes();
            let Some(pw) = password.map(str::as_bytes) else {
                bail!(AuthError::PasswordRequired);
            };
            let message = Msg::default().u32(user.len() as u32).u32(pw.len() as u32).bytes(user).bytes(pw);
            w.write_all(&message.0).await?;
        }
    }
    w.flush().await?;

    // SecurityResult: always in 3.8, only after auth before that.
    if version == Version::V3_8 || encrypted || proof != Proof::None {
        let result = r.u32().await?;
        if result != 0 {
            let reason = if version == Version::V3_8 { read_reason(&mut r).await } else { String::new() };
            // (Peek ends the sentence itself.)
            bail!(AuthError::Rejected(reason.trim_end_matches('.').to_string()));
        }
    }

    // ClientInit / ServerInit
    w.write_all(&[how.shared as u8]).await?;
    w.flush().await?;
    let width = r.u16().await?;
    let height = r.u16().await?;
    r.skip(16).await?; // server pixel format; we replace it
    let name_len = r.u32().await? as usize;
    let name = String::from_utf8_lossy(&r.vec(name_len.min(1 << 16)).await?).into_owned();
    Ok(SignedIn { reader: r, writer: w, init: ServerInit { width, height, name }, encrypted })
}

/// VeNCrypt 0.2: agree on TLS with a certificate, and on the sign-in inside it.
async fn choose_encryption<R, W>(r: &mut Reader<R>, w: &mut W, credentials: &Credentials) -> anyhow::Result<Proof>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut version = [0u8; 2];
    r.exact(&mut version).await?;
    if version < [0, 2] {
        bail!("the server's encryption (VeNCrypt {}.{}) is too old", version[0], version[1]);
    }
    w.write_all(&[0, 2]).await?;
    if r.u8().await? != 0 {
        bail!("the server refused VeNCrypt 0.2");
    }
    let mut offered = Vec::new();
    for _ in 0..r.u8().await? {
        offered.push(r.u32().await?);
    }
    let password = credentials.password.as_deref().is_some_and(|p| !p.is_empty());
    let user = credentials.username.as_deref().is_some_and(|u| !u.is_empty());
    // A user name is only of use to Plain; without one, the password alone.
    let order = match (password, user) {
        (false, _) => [X509_NONE, X509_PLAIN, X509_VNC],
        (true, true) => [X509_PLAIN, X509_VNC, X509_NONE],
        (true, false) => [X509_VNC, X509_PLAIN, X509_NONE],
    };
    let Some(pick) = order.into_iter().find(|kind| offered.contains(kind)) else {
        bail!(NoCertificate);
    };
    if pick != X509_NONE && !password {
        bail!(AuthError::PasswordRequired);
    }
    w.write_all(&pick.to_be_bytes()).await?;
    if r.u8().await? != 1 {
        bail!("the server cannot encrypt right now");
    }
    Ok(match pick {
        X509_PLAIN => Proof::Plain,
        X509_VNC => Proof::Vnc,
        _ => Proof::None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(parse_version(b"RFB 003.008\n").unwrap(), Version::V3_8);
        assert_eq!(parse_version(b"RFB 003.889\n").unwrap(), Version::V3_8);
        assert_eq!(parse_version(b"RFB 003.003\n").unwrap(), Version::V3_3);
        assert_eq!(parse_version(b"RFB 003.007\n").unwrap(), Version::V3_7);
        assert!(parse_version(b"SSH-2.0-Open").is_err());
    }

    #[test]
    fn vnc_auth_des_vector() {
        // FIPS test vector: key 133457799BBCDFF1, P 0123456789ABCDEF -> C 85E813540F0AB405.
        // VNC mirrors each key byte, so pass the mirrored key as "password".
        let key: Vec<u8> =
            [0x13u8, 0x34, 0x57, 0x79, 0x9B, 0xBC, 0xDF, 0xF1].iter().map(|b| b.reverse_bits()).collect();
        let mut challenge = [0u8; 16];
        challenge[..8].copy_from_slice(&[0x01, 0x23, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF]);
        challenge[8..].copy_from_slice(&[0x01, 0x23, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF]);
        let resp = vnc_auth_response(&challenge, &key);
        assert_eq!(&resp[..8], &[0x85, 0xE8, 0x13, 0x54, 0x0F, 0x0A, 0xB4, 0x05]);
        assert_eq!(&resp[..8], &resp[8..]);
    }

    #[tokio::test]
    async fn handshake_none_auth_3_8() {
        let (client, mut server) = tokio::io::duplex(4096);
        let srv = tokio::spawn(async move {
            use tokio::io::AsyncReadExt;
            server.write_all(b"RFB 003.008\n").await.unwrap();
            let mut v = [0u8; 12];
            server.read_exact(&mut v).await.unwrap();
            assert_eq!(&v, b"RFB 003.008\n");
            server.write_all(&[1, SEC_NONE]).await.unwrap();
            assert_eq!(server.read_u8().await.unwrap(), SEC_NONE);
            server.write_all(&0u32.to_be_bytes()).await.unwrap();
            assert_eq!(server.read_u8().await.unwrap(), 1); // shared
            let mut init = vec![];
            init.extend_from_slice(&800u16.to_be_bytes());
            init.extend_from_slice(&600u16.to_be_bytes());
            init.extend_from_slice(&[0; 16]);
            init.extend_from_slice(&4u32.to_be_bytes());
            init.extend_from_slice(b"desk");
            server.write_all(&init).await.unwrap();
        });
        let init = sign_in(client, None, None, |_| {}).await.unwrap().init;
        assert_eq!((init.width, init.height, init.name.as_str()), (800, 600, "desk"));
        srv.await.unwrap();
    }

    async fn sign_in(
        client: tokio::io::DuplexStream,
        password: Option<&str>,
        known_identity: Option<&str>,
        identity: impl Fn(String),
    ) -> anyhow::Result<SignedIn> {
        let credentials = Credentials { password: password.map(Into::into), ..Default::default() };
        let how = SignIn {
            host: "desk",
            credentials: &credentials,
            known_identity,
            encrypt: true,
            shared: true,
            stats: None,
        };
        handshake(Box::new(client), &how, identity).await
    }

    /// A server with VeNCrypt that offers `kinds`; what it was told as the
    /// password inside TLS, if it came to that.
    async fn encrypting(mut s: tokio::io::DuplexStream, kinds: Vec<u32>) -> std::io::Result<String> {
        use tokio::io::AsyncReadExt;
        use tokio_rustls::rustls::{ServerConfig, crypto::aws_lc_rs, pki_types::PrivatePkcs8KeyDer};
        s.write_all(b"RFB 003.008\n").await?;
        s.read_exact(&mut [0; 12]).await?;
        s.write_all(&[2, SEC_VNC, SEC_VENCRYPT]).await?;
        assert_eq!(s.read_u8().await?, SEC_VENCRYPT);
        s.write_all(&[0, 2]).await?;
        assert_eq!(s.read_u16().await?, 2);
        s.write_all(&[0, kinds.len() as u8]).await?;
        for kind in kinds {
            s.write_u32(kind).await?;
        }
        assert_eq!(s.read_u32().await?, X509_PLAIN);
        s.write_all(&[1]).await?;
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = rcgen::CertificateParams::new(vec!["other".into()]).unwrap().self_signed(&key).unwrap();
        let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert.der().clone()], PrivatePkcs8KeyDer::from(key.serialize_der()).into())
            .unwrap();
        let mut s = tokio_rustls::TlsAcceptor::from(Arc::new(config)).accept(s).await?;
        let (user, password) = (s.read_u32().await?, s.read_u32().await?);
        let mut said = vec![0; (user + password) as usize];
        s.read_exact(&mut said).await?;
        s.write_u32(0).await?;
        assert_eq!(s.read_u8().await?, 1);
        s.write_all(&[3, 32, 2, 88]).await?;
        s.write_all(&[0; 16]).await?;
        s.write_all(&[0, 0, 0, 4]).await?;
        s.write_all(b"desk").await?;
        s.flush().await?;
        Ok(String::from_utf8(said).unwrap())
    }

    #[tokio::test]
    async fn encrypted_sign_in() {
        let (client, server) = tokio::io::duplex(4096);
        let server = tokio::spawn(encrypting(server, vec![258, X509_PLAIN]));
        let seen = std::sync::Mutex::new(String::new());
        let done = sign_in(client, Some("hunter22"), None, |f| *seen.lock().unwrap() = f).await.unwrap();
        assert!(done.encrypted);
        assert_eq!((done.init.width, done.init.name.as_str()), (800, "desk"));
        assert_eq!(server.await.unwrap().unwrap(), "hunter22");
        assert_eq!(seen.lock().unwrap().len(), 32 * 3 - 1);
    }

    #[tokio::test]
    async fn changed_certificate_is_not_told_the_password() {
        let (client, server) = tokio::io::duplex(4096);
        let server = tokio::spawn(encrypting(server, vec![X509_PLAIN]));
        let seen = std::sync::Mutex::new(String::new());
        let result = sign_in(client, Some("hunter22"), Some("00:11"), |f| *seen.lock().unwrap() = f).await;
        assert!(result.err().unwrap().to_string().contains("changed"));
        assert!(!seen.lock().unwrap().is_empty(), "the UI hears the new one");
        assert!(server.await.unwrap().is_err(), "the line ended before a password");
    }

    #[tokio::test]
    async fn encryption_without_a_certificate_is_told_apart() {
        let (client, server) = tokio::io::duplex(4096);
        tokio::spawn(encrypting(server, vec![257, 258, 259]));
        let error = sign_in(client, Some("hunter22"), None, |_| {}).await.err().unwrap();
        assert!(error.is::<NoCertificate>(), "{error:#}");
    }

    #[tokio::test]
    async fn missing_password_is_asked_for() {
        let (client, server) = tokio::io::duplex(4096);
        tokio::spawn(encrypting(server, vec![X509_PLAIN]));
        let error = sign_in(client, None, None, |_| {}).await.err().unwrap();
        assert!(matches!(error.downcast_ref(), Some(AuthError::PasswordRequired)), "{error:#}");
    }
}
