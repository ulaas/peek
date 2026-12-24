use crate::grab::{Grab, GrabMode};
use crate::icons;
use crate::keymap;
use crate::logo;
use crate::player::PlayerView;
use crate::theme;
use crate::update::{self, Updater};
use crate::util;
use crate::view::{Phase, SessionView, ToastKind, ViewAction};
use crate::widgets;
use egui::{Align, Color32, Key, KeyboardShortcut, Layout, Modifiers, RichText, Vec2};
use peek_core::{Credentials, Endpoint, Protocol, SessionCommand};
use peek_store::{Profile, Resolution, ScaleMode, Store, Theme, Trust, Vault};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use uuid::Uuid;

// A handful of tabs that live as long as the window: boxing the session would only add indirection.
#[allow(clippy::large_enum_variant)]
enum Tab {
    Session(SessionView),
    Player(PlayerView),
}

/// An open session on the home screen: tab index, title, live thumbnail (texture and size), status color.
type LiveTab = (usize, String, Option<(egui::TextureId, Vec2)>, Color32);

impl Tab {
    fn title(&self) -> &str {
        match self {
            Tab::Session(s) => &s.title,
            Tab::Player(p) => &p.title,
        }
    }
}

struct Toast {
    text: String,
    kind: ToastKind,
    until: Instant,
}

struct Editor {
    profile: Profile,
    address: String,
    user: String,
    password: String,
    has_saved_password: bool,
    is_new: bool,
    error: Option<String>,
    /// Custom width and height fields are showing.
    custom_size: bool,
    /// Selected tab in the editor.
    tab: usize,
}

struct Palette {
    query: String,
    selected: usize,
}

#[derive(Clone)]
enum Command {
    Connect(Uuid),
    QuickConnect(String),
    NewConnection,
    OpenRecording,
    ImportRdp,
    OpenRecordingsFolder,
    ToggleFullscreen,
    ToggleSidebar,
    ToggleToolbar,
    Settings,
    CloseTab,
    SetTheme(Theme),
    CtrlAltDel,
    ToggleRecording,
    Home,
    About,
    ExportMp4,
    CheckUpdates,
}

/// An update asking before it goes on, because the restart cuts off sessions or an export.
#[derive(Clone, Copy, PartialEq)]
enum UpdateConfirm {
    /// Before anything is downloaded.
    Start,
    /// The update is ready; sessions were opened or an export started while it downloaded.
    Restart,
}

struct CertWarning {
    session: u64,
    endpoint: Endpoint,
    previous: String,
    current: String,
}

pub struct PeekApp {
    rt: tokio::runtime::Handle,
    store: Store,
    tabs: Vec<Tab>,
    active: Option<usize>,
    next_id: u64,
    quick: String,
    quick_error: Option<String>,
    focus_quick: bool,
    search: String,
    editor: Option<Editor>,
    settings_open: bool,
    palette: Option<Palette>,
    toasts: Vec<Toast>,
    fullscreen: bool,
    keyboard_layout: u32,
    desired_px: (u32, u32),
    confirm_delete: Option<Uuid>,
    cert_warning: Option<CertWarning>,
    grab: Grab,
    window_focused: bool,
    /// Highlighted row in the connection list.
    selected: Option<Uuid>,
    about_open: bool,
    logo: egui::TextureHandle,
    /// Session shown last frame, to hand it keyboard focus on tab switches.
    last_shown: Option<u64>,
    updater: Updater,
    update_confirm: Option<UpdateConfirm>,
    /// The user agreed that the update restarts Peek in the middle of sessions or an export.
    restart_agreed: bool,
}

/// Credentials are keyed by endpoint so quick connect and saved
/// connections to the same account share one keychain entry.
fn vault_key(e: &Endpoint) -> String {
    format!("{}://{}@{}:{}", e.protocol.scheme(), e.username.as_deref().unwrap_or(""), e.host.to_lowercase(), e.port)
}

fn open_in_file_manager(path: &std::path::Path) {
    let _ = std::fs::create_dir_all(path);
    #[cfg(windows)]
    let cmd = "explorer";
    #[cfg(target_os = "macos")]
    let cmd = "open";
    #[cfg(not(any(windows, target_os = "macos")))]
    let cmd = "xdg-open";
    let _ = std::process::Command::new(cmd).arg(path).spawn();
}

/// RDP Experience settings as rows of the editor grid: a speed preset fills
/// in the effects; changing any effect makes the set Custom.
fn experience_editor(ui: &mut egui::Ui, o: &mut peek_store::ProfileOptions, label_w: f32, field_w: f32) {
    use peek_core::{ConnectionSpeed, Experience};
    let row = |ui: &mut egui::Ui, label: &str| {
        ui.allocate_ui_with_layout(Vec2::new(label_w, 28.0), Layout::right_to_left(Align::Center), |ui| {
            ui.set_min_size(Vec2::new(label_w, 28.0));
            ui.label(RichText::new(label).color(ui.visuals().weak_text_color()));
        });
    };
    row(ui, "Connection speed");
    egui::ComboBox::from_id_salt("ed-speed").selected_text(o.speed.label()).width(field_w).show_ui(ui, |ui| {
        for p in ConnectionSpeed::PRESETS {
            if ui.selectable_label(o.speed == p, p.label()).clicked() {
                o.speed = p;
                o.experience = p.experience();
            }
        }
        if o.speed == ConnectionSpeed::Custom {
            let _ = ui.selectable_label(true, ConnectionSpeed::Custom.label());
        }
    });
    ui.end_row();
    let before = o.experience;
    let e = &mut o.experience;
    row(ui, "Effects");
    egui::Grid::new("ed-effects").num_columns(2).spacing([20.0, 6.0]).show(ui, |ui| {
        ui.checkbox(&mut e.wallpaper, "Desktop background");
        ui.checkbox(&mut e.font_smoothing, "Font smoothing");
        ui.end_row();
        ui.checkbox(&mut e.desktop_composition, "Desktop composition");
        ui.checkbox(&mut e.visual_styles, "Visual styles");
        ui.end_row();
        ui.checkbox(&mut e.window_drag, "Contents while dragging");
        ui.checkbox(&mut e.menu_animations, "Menu animation");
        ui.end_row();
    });
    ui.end_row();
    row(ui, "Colors");
    egui::ComboBox::from_id_salt("ed-depth")
        .selected_text(Experience::color_depth_label(e.color_depth))
        .width(field_w)
        .show_ui(ui, |ui| {
            for d in Experience::COLOR_DEPTHS {
                ui.selectable_value(&mut e.color_depth, d, Experience::color_depth_label(d));
            }
        });
    ui.end_row();
    row(ui, "Bandwidth");
    ui.checkbox(&mut e.compression, "Compress the stream (less traffic, a little more CPU)");
    ui.end_row();
    if e.color_depth != 32 {
        ui.label("");
        ui.label(RichText::new("Below 32-bit the server cannot use RemoteFX and sends plain bitmaps.").small().weak());
        ui.end_row();
    }
    if o.experience != before {
        o.speed = ConnectionSpeed::matching(&o.experience);
    }
}

/// Screen size choice: match the window, a common preset, or a custom size.
fn resolution_picker(ui: &mut egui::Ui, res: &mut Resolution, custom: &mut bool, protocol: Protocol) {
    ui.vertical(|ui| {
        let selected = if *custom { "Custom".to_string() } else { res.label() };
        egui::ComboBox::from_id_salt("ed-resolution").selected_text(selected).width(200.0).show_ui(ui, |ui| {
            if ui
                .selectable_label(*res == Resolution::Window && !*custom, "Match window")
                .on_hover_text("Follows the window when it is resized")
                .clicked()
            {
                *res = Resolution::Window;
                *custom = false;
            }
            ui.separator();
            for (w, h) in Resolution::PRESETS {
                let r = Resolution::Fixed { width: w, height: h };
                let text =
                    if r == Resolution::default() { format!("{w} × {h}   (default)") } else { format!("{w} × {h}") };
                if ui.selectable_label(*res == r && !*custom, text).clicked() {
                    *res = r;
                    *custom = false;
                }
            }
            ui.separator();
            if ui.selectable_label(*custom, "Custom…").clicked() {
                *custom = true;
                if *res == Resolution::Window {
                    *res = Resolution::default();
                }
            }
        });
        if *custom && let Resolution::Fixed { width, height } = res {
            let (mut w, mut h) = (*width, *height);
            ui.horizontal(|ui| {
                ui.add(egui::DragValue::new(&mut w).range(200..=8192).speed(8).suffix(" px"));
                ui.label("×");
                ui.add(egui::DragValue::new(&mut h).range(200..=8192).speed(8).suffix(" px"));
            });
            *res = Resolution::fixed(w, h);
        }
        if protocol == Protocol::Vnc && *res != Resolution::Window {
            ui.label(
                RichText::new("VNC servers pick their own size; this only applies with Match window").small().weak(),
            );
        }
    });
}

/// Hairline around the undecorated window so it stays distinct from what is behind it.
/// What About says about this build, as `(name, value)`, the version first. `config` is the
/// settings folder.
fn about_facts(config: &std::path::Path) -> Vec<(&'static str, String)> {
    vec![
        ("Version", logo::VERSION.to_string()),
        ("Commit", logo::COMMIT.to_string()),
        ("Build", format!("{} · {}", logo::BUILD_DATE, logo::PROFILE)),
        ("Platform", format!("{} / {}", std::env::consts::OS, std::env::consts::ARCH)),
        ("Renderer", "wgpu".to_string()),
        ("Settings", config.display().to_string()),
    ]
}

/// The text "Copy info" puts on the clipboard: `Peek` and a `Name: value` line for each fact.
fn about_copy_text(facts: &[(&'static str, String)]) -> String {
    let lines: Vec<String> = facts.iter().map(|(k, v)| format!("{k}: {v}")).collect();
    format!(
        "Peek
{}",
        lines.join(
            "
"
        )
    )
}

/// Room the native macOS window buttons take at the left end of the title bar.
const MAC_TRAFFIC_LIGHTS_WIDTH: f32 = 70.0;

fn window_border(ctx: &egui::Context) {
    if ctx.input(|i| i.viewport().maximized.unwrap_or(false)) {
        return;
    }
    let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("window-border")));
    let color = ctx.global_style().visuals.widgets.noninteractive.bg_stroke.color;
    painter.rect_stroke(ctx.content_rect(), 0.0, egui::Stroke::new(1.0, color), egui::StrokeKind::Inside);
}

/// Send a Wake-on-LAN magic packet to the broadcast address.
fn wake_on_lan(mac: &str) -> anyhow::Result<()> {
    let bytes: Vec<u8> = mac
        .split([':', '-'])
        .map(|h| u8::from_str_radix(h.trim(), 16))
        .collect::<Result<_, _>>()
        .map_err(|_| anyhow::anyhow!("\"{mac}\" is not a MAC address"))?;
    anyhow::ensure!(bytes.len() == 6, "\"{mac}\" is not a MAC address");
    let mut packet = vec![0xFFu8; 6];
    for _ in 0..16 {
        packet.extend_from_slice(&bytes);
    }
    let sock = std::net::UdpSocket::bind("0.0.0.0:0")?;
    sock.set_broadcast(true)?;
    sock.send_to(&packet, "255.255.255.255:9")?;
    Ok(())
}

impl PeekApp {
    pub fn new(cc: &eframe::CreationContext<'_>, rt: tokio::runtime::Handle, arg: Option<String>) -> Self {
        let store = Store::load().unwrap_or_else(|e| {
            tracing::error!("cannot load settings: {e:#}");
            Store::in_memory(std::env::temp_dir().join("peek"))
        });
        theme::install(&cc.egui_ctx, store.settings.theme);
        let updater = Updater::new(store.settings.update_seen.as_deref());
        let mut app = Self {
            rt,
            store,
            tabs: Vec::new(),
            active: None,
            next_id: 1,
            quick: String::new(),
            quick_error: None,
            focus_quick: true,
            search: String::new(),
            editor: None,
            settings_open: false,
            palette: None,
            toasts: Vec::new(),
            fullscreen: false,
            keyboard_layout: keymap::local_keyboard_layout(),
            desired_px: (1920, 1080),
            confirm_delete: None,
            cert_warning: None,
            grab: Grab::new(&cc.egui_ctx),
            window_focused: true,
            selected: None,
            about_open: false,
            last_shown: None,
            logo: logo::texture(&cc.egui_ctx),
            updater,
            update_confirm: None,
            restart_agreed: false,
        };
        app.updater.clean_up();
        match Updater::restart_note() {
            Some(Ok(text)) => {
                tracing::info!("update: {text}");
                app.toast_for(text, ToastKind::Success, 8)
            }
            Some(Err(text)) => {
                tracing::warn!("update: {text}");
                app.toast_for(text, ToastKind::Warning, 12)
            }
            None => {}
        }
        if app.updater.version().is_none() {
            app.store.settings.update_seen = None;
        }
        // Once a day, unless turned off. A debug build is a developer's and only checks when asked.
        let s = &app.store.settings;
        if !cfg!(debug_assertions) && update::check_due(s.check_updates, s.last_update_check, peek_store::now_unix()) {
            app.updater.check(false, Self::update_notify(&cc.egui_ctx));
        }
        #[cfg(feature = "update-test-feed")]
        if std::env::var_os("PEEK_UPDATE_TEST_AUTO").is_some() {
            app.updater.check(true, Self::update_notify(&cc.egui_ctx));
        }
        // Started with a file or address: that tab gets the keyboard, not quick connect.
        app.focus_quick = arg.is_none();
        if let Some(a) = arg {
            app.open_arg(&cc.egui_ctx, a);
        }
        app
    }

    /// A recording to play, an `.rdp` file to import, or an address to connect to.
    fn open_arg(&mut self, ctx: &egui::Context, a: String) {
        match a {
            a if a.to_lowercase().ends_with(".peekrec") => self.open_recording(PathBuf::from(a)),
            a if a.to_lowercase().ends_with(".rdp") => self.import_rdp(std::path::Path::new(&a)),
            a => self.quick_connect(ctx, &a),
        }
    }

    fn toast(&mut self, text: impl Into<String>, kind: ToastKind) {
        self.toast_for(text, kind, 4);
    }

    /// A toast that stays for `secs`, for news that should not be missed.
    fn toast_for(&mut self, text: impl Into<String>, kind: ToastKind, secs: u64) {
        self.toasts.push(Toast { text: text.into(), kind, until: Instant::now() + Duration::from_secs(secs) });
    }

    fn save_library(&mut self) {
        if let Err(e) = self.store.save_library() {
            self.toast(format!("Could not save connections: {e}"), ToastKind::Warning);
        }
    }

    fn save_settings(&mut self) {
        if let Err(e) = self.store.save_settings() {
            self.toast(format!("Could not save settings: {e}"), ToastKind::Warning);
        }
    }

    fn session_mut(&mut self, id: u64) -> Option<&mut SessionView> {
        self.tabs.iter_mut().find_map(|t| match t {
            Tab::Session(s) if s.id == id => Some(s),
            _ => None,
        })
    }

    fn active_session_mut(&mut self) -> Option<&mut SessionView> {
        match self.active.and_then(|i| self.tabs.get_mut(i)) {
            Some(Tab::Session(s)) => Some(s),
            _ => None,
        }
    }

    fn any_session_focused(&self) -> bool {
        self.tabs.iter().any(|t| matches!(t, Tab::Session(s) if s.has_keyboard_focus()))
    }

    // ------------------------------------------------------------------ connect

    fn open_endpoint(&mut self, ctx: &egui::Context, endpoint: Endpoint, profile_id: Option<Uuid>) {
        // Re-use a live tab for the same target instead of opening a second session.
        if let Some(i) =
            self.tabs.iter().position(|t| matches!(t, Tab::Session(s) if s.endpoint == endpoint && s.is_live()))
        {
            self.active = Some(i);
            return;
        }
        let profile = profile_id
            .and_then(|id| self.store.library.get(id))
            .or_else(|| self.store.library.find_endpoint(&endpoint))
            .cloned();
        let (title, options, pid, domain) = match &profile {
            Some(p) => (p.name.clone(), p.options.clone(), Some(p.id), p.domain.clone()),
            None => (endpoint.host.clone(), Default::default(), None, None),
        };
        let id = self.next_id;
        self.next_id += 1;
        let key = vault_key(&endpoint);
        let mut view = SessionView::new(id, endpoint.clone(), title, options, key.clone());
        view.profile_id = pid;
        view.show_stats = self.store.settings.show_stats;

        let password = Vault::get(&key);
        let ready = match endpoint.protocol {
            Protocol::Rdp => password.is_some() && endpoint.username.is_some(),
            Protocol::Vnc => true,
            Protocol::Ssh => false,
        };
        if ready {
            let creds = Credentials { username: endpoint.username.clone(), password, domain };
            view.connect(&self.rt, ctx, creds, self.desired_px, self.keyboard_layout);
        }
        if let Some(pid) = pid {
            self.store.library.touch(pid);
            self.save_library();
        }
        self.tabs.push(Tab::Session(view));
        self.active = Some(self.tabs.len() - 1);
    }

    fn quick_connect(&mut self, ctx: &egui::Context, text: &str) {
        match Endpoint::parse(text) {
            Ok(e) => {
                self.quick_error = None;
                self.quick.clear();
                self.focus_quick = false;
                self.open_endpoint(ctx, e, None);
            }
            Err(e) => self.quick_error = Some(e.to_string()),
        }
    }

    fn submit_credentials(&mut self, ctx: &egui::Context, id: u64, user: String, password: String, remember: bool) {
        let (rt, layout, desired) = (self.rt.clone(), self.keyboard_layout, self.desired_px);
        let mut toast = None;
        let mut profile_update = None;
        let pid = self.session_mut(id).and_then(|v| v.profile_id);
        let domain = pid.and_then(|pid| self.store.library.get(pid)).and_then(|p| p.domain.clone());
        let Some(view) = self.session_mut(id) else { return };
        if !user.trim().is_empty() {
            view.endpoint.username = Some(user.trim().to_string());
        }
        view.vault_key = vault_key(&view.endpoint);
        let password = if password.is_empty() { Vault::get(&view.vault_key) } else { Some(password) };
        if remember
            && let Some(pw) = &password
            && let Err(e) = Vault::set(&view.vault_key, pw)
        {
            toast = Some(format!("Could not save the password: {e}"));
        }
        if let Some(pid) = view.profile_id {
            profile_update = Some((pid, view.endpoint.username.clone()));
        }
        let ready = match view.endpoint.protocol {
            Protocol::Rdp => password.is_some() && view.endpoint.username.is_some(),
            _ => true,
        };
        if ready {
            let creds = Credentials { username: view.endpoint.username.clone(), password, domain };
            view.connect(&rt, ctx, creds, desired, layout);
        } else {
            view.phase = Phase::NeedCredentials { message: None };
        }
        if let Some((pid, user)) = profile_update
            && let Some(p) = self.store.library.get_mut(pid)
            && p.endpoint.username != user
        {
            p.endpoint.username = user;
            self.save_library();
        }
        if let Some(t) = toast {
            self.toast(t, ToastKind::Warning);
        }
    }

    fn open_recording(&mut self, path: PathBuf) {
        match PlayerView::open(path) {
            Ok(p) => {
                self.tabs.push(Tab::Player(p));
                self.active = Some(self.tabs.len() - 1);
            }
            Err(e) => self.toast(format!("Cannot open recording: {e:#}"), ToastKind::Warning),
        }
    }

    fn import_rdp(&mut self, path: &std::path::Path) {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        match std::fs::read(path).map_err(anyhow::Error::from).and_then(|b| peek_store::import_rdp_file(&b, &name)) {
            Ok(p) => {
                let label = p.name.clone();
                if self.store.library.find_endpoint(&p.endpoint).is_some() {
                    self.toast(format!("{label} is already in your connections"), ToastKind::Info);
                    return;
                }
                self.store.library.upsert(p);
                self.save_library();
                self.toast(format!("Imported {label}"), ToastKind::Success);
            }
            Err(e) => self.toast(format!("Cannot import {name}: {e:#}"), ToastKind::Warning),
        }
    }

    fn close_tab(&mut self, i: usize) {
        if i < self.tabs.len() {
            self.tabs.remove(i);
            self.active = match self.active {
                _ if self.tabs.is_empty() => None,
                Some(a) if a > i => Some(a - 1),
                Some(a) if a == i => Some(i.min(self.tabs.len() - 1)),
                other => other,
            };
        }
    }

    fn set_fullscreen(&mut self, ctx: &egui::Context, on: bool) {
        self.fullscreen = on;
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(on));
    }

    fn handle_action(&mut self, ctx: &egui::Context, id: u64, action: ViewAction) {
        match action {
            ViewAction::ToggleFullscreen => self.set_fullscreen(ctx, !self.fullscreen),
            ViewAction::SubmitCredentials { user, password, remember } => {
                self.submit_credentials(ctx, id, user, password, remember)
            }
            ViewAction::Close => {
                if let Some(i) = self.tabs.iter().position(|t| matches!(t, Tab::Session(s) if s.id == id)) {
                    self.close_tab(i);
                }
            }
            ViewAction::Toast(t, k) => self.toast(t, k),
            ViewAction::SaveSettings => self.save_settings(),
            ViewAction::StartRecording => {
                let dir = self.store.recordings_dir();
                if let Some(v) = self.session_mut(id) {
                    match v.start_recording(dir) {
                        Ok(p) => {
                            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                            self.toast(format!("Recording to {name}"), ToastKind::Info);
                        }
                        Err(e) => self.toast(format!("Cannot start recording: {e:#}"), ToastKind::Warning),
                    }
                }
            }
            ViewAction::StopRecording => {
                if let Some(info) = self.session_mut(id).and_then(|v| v.stop_recording()) {
                    self.toast(
                        format!("Recording saved: {} in {}", util::human_bytes(info.bytes), util::clock(info.duration)),
                        ToastKind::Success,
                    );
                }
            }
            ViewAction::ServerIdentity(fp) => {
                let Some(endpoint) = self.session_mut(id).map(|v| v.endpoint.clone()) else { return };
                match self.store.known_hosts.check(&endpoint, &fp) {
                    Trust::Known => {}
                    Trust::New => {
                        let _ = self.store.save_known_hosts();
                        self.toast(format!("Saved the certificate of {}", endpoint.host), ToastKind::Info);
                    }
                    Trust::Changed { previous } => {
                        self.cert_warning = Some(CertWarning { session: id, endpoint, previous, current: fp });
                    }
                }
            }
            ViewAction::Connected => {
                // Successful quick connects join the library so they show up in Recent.
                let Some(v) = self.session_mut(id) else { return };
                if v.profile_id.is_none() {
                    let mut p = Profile::new(v.endpoint.clone());
                    p.last_used = Some(peek_store::now_unix());
                    v.profile_id = Some(p.id);
                    self.store.library.upsert(p);
                    self.save_library();
                }
            }
        }
    }

    fn run_command(&mut self, ctx: &egui::Context, cmd: Command) {
        match cmd {
            Command::Connect(id) => {
                if let Some(p) = self.store.library.get(id) {
                    let e = p.endpoint.clone();
                    self.open_endpoint(ctx, e, Some(id));
                }
            }
            Command::QuickConnect(s) => self.quick_connect(ctx, &s),
            Command::NewConnection => self.open_editor(None),
            Command::OpenRecording => {
                if let Some(path) = rfd::FileDialog::new()
                    .add_filter("Peek recording", &["peekrec"])
                    .set_directory(self.store.recordings_dir())
                    .pick_file()
                {
                    self.open_recording(path);
                }
            }
            Command::ImportRdp => {
                if let Some(paths) = rfd::FileDialog::new().add_filter("Remote Desktop file", &["rdp"]).pick_files() {
                    for p in paths {
                        self.import_rdp(&p);
                    }
                }
            }
            Command::OpenRecordingsFolder => open_in_file_manager(&self.store.recordings_dir()),
            Command::ToggleFullscreen => self.set_fullscreen(ctx, !self.fullscreen),
            Command::ToggleSidebar => {
                self.store.settings.sidebar_open = !self.store.settings.sidebar_open;
                self.save_settings();
            }
            Command::ToggleToolbar => {
                if let Some(s) = self.active_session_mut() {
                    s.toggle_toolbar();
                }
            }
            Command::Settings => self.settings_open = true,
            Command::CloseTab => {
                if let Some(i) = self.active {
                    self.close_tab(i);
                }
            }
            Command::SetTheme(t) => {
                self.store.settings.theme = t;
                theme::apply_preference(ctx, t);
                self.save_settings();
            }
            Command::CtrlAltDel => {
                if let Some(s) = self.active_session_mut() {
                    s.send(SessionCommand::CtrlAltDel);
                }
            }
            Command::ToggleRecording => {
                if let Some(s) = self.active_session_mut() {
                    let id = s.id;
                    let action =
                        if s.recorder.is_some() { ViewAction::StopRecording } else { ViewAction::StartRecording };
                    self.handle_action(ctx, id, action);
                }
            }
            Command::Home => self.active = None,
            Command::About => self.about_open = true,
            Command::ExportMp4 => {
                // The recording on screen, or one picked from disk.
                if !matches!(self.active.and_then(|i| self.tabs.get(i)), Some(Tab::Player(_))) {
                    let Some(path) = rfd::FileDialog::new()
                        .add_filter("Peek recording", &["peekrec"])
                        .set_directory(self.store.recordings_dir())
                        .pick_file()
                    else {
                        return;
                    };
                    self.open_recording(path);
                }
                if let Some(Tab::Player(p)) = self.active.and_then(|i| self.tabs.get_mut(i)) {
                    p.export_dialog(ctx);
                }
            }
            Command::CheckUpdates => {
                // About shows the answer and, if there is one, the update.
                self.updater.check(true, Self::update_notify(ctx));
                self.about_open = true;
            }
        }
    }

    // ------------------------------------------------------------------ updates

    /// What a restart would cut off, in words; `None` if Peek is idle.
    fn restart_interrupts(&self) -> Option<String> {
        let sessions = self.tabs.iter().filter(|t| matches!(t, Tab::Session(s) if s.is_live())).count();
        let exporting = self.tabs.iter().any(|t| matches!(t, Tab::Player(p) if p.exporting()));
        let mut parts = Vec::new();
        match sessions {
            0 => {}
            1 => parts.push("disconnects the open session".to_string()),
            n => parts.push(format!("disconnects the {n} open sessions")),
        }
        if exporting {
            parts.push("stops the MP4 export in progress".to_string());
        }
        (!parts.is_empty()).then(|| parts.join(" and "))
    }

    /// Wakes the UI when an update thread has something to show.
    fn update_notify(ctx: &egui::Context) -> std::sync::Arc<dyn Fn() + Send + Sync> {
        let ctx = ctx.clone();
        std::sync::Arc::new(move || ctx.request_repaint())
    }

    /// The click on "Update and restart". Nothing is downloaded before it; if
    /// the restart would cut something off, it asks first.
    fn begin_update(&mut self, ctx: &egui::Context) {
        let kind = self.updater.kind();
        if kind.action().is_none() {
            return;
        }
        // A disk image that is only opened restarts nothing.
        if self.restart_interrupts().is_some() && kind.restarts() {
            self.update_confirm = Some(UpdateConfirm::Start);
        } else {
            self.restart_agreed = false;
            self.updater.install(Self::update_notify(ctx));
        }
    }

    /// Hand over to the new version and close. If it does not start, the
    /// previous version is still in place and Peek stays open.
    fn restart_for_update(&mut self, ctx: &egui::Context) {
        // Saved now: the new Peek reads the settings while this one is still closing.
        self.save_settings();
        match self.updater.relaunch() {
            Ok(()) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            Err(e) => self.toast_for(e, ToastKind::Warning, 12),
        }
    }

    fn poll_updates(&mut self, ctx: &egui::Context) {
        for event in self.updater.poll() {
            match event {
                update::Event::Checked { found, manual } => {
                    self.store.settings.last_update_check = Some(peek_store::now_unix());
                    self.store.settings.update_seen = found.clone();
                    self.save_settings();
                    #[cfg(feature = "update-test-feed")]
                    if found.is_some() && std::env::var_os("PEEK_UPDATE_TEST_AUTO").is_some() {
                        self.begin_update(ctx);
                    }
                    match found {
                        Some(v) => {
                            self.toast_for(format!("Peek {v} is available. Open About to update."), ToastKind::Info, 8)
                        }
                        None if manual => self.toast("Peek is up to date", ToastKind::Success),
                        None => {}
                    }
                }
                update::Event::CheckFailed { error, manual } => {
                    tracing::warn!("update check failed: {error}");
                    if manual {
                        self.toast_for(format!("Could not check for updates: {error}"), ToastKind::Warning, 8);
                    }
                }
                update::Event::Ready => {
                    if self.restart_interrupts().is_none() || self.restart_agreed {
                        self.restart_for_update(ctx);
                    } else {
                        self.update_confirm = Some(UpdateConfirm::Restart);
                    }
                }
                update::Event::Downloaded(image) => {
                    util::open_file(&image);
                    let text = "The update is open. Quit Peek, then drag the new Peek to Applications.";
                    self.toast_for(text, ToastKind::Success, 12);
                }
                update::Event::InstallFailed(error) => {
                    tracing::warn!("update failed: {error}");
                    self.toast_for(format!("The update was not installed: {error}"), ToastKind::Warning, 12);
                }
            }
        }
    }

    /// Update status and actions, shown in About and in Settings.
    fn update_panel(&mut self, ui: &mut egui::Ui) {
        use update::{Phase, Stage};
        let ctx = ui.ctx().clone();
        let version = self.updater.version().unwrap_or_default().to_string();
        let page = self.updater.page().to_string();
        let phase = self.updater.phase().clone();
        let release_page = |ui: &mut egui::Ui| {
            if ui.button(format!("{}  Release page", icons::ARROW_SQUARE_OUT)).on_hover_text(&page).clicked() {
                util::open_url(&page);
            }
        };
        match &phase {
            Phase::Idle => {}
            Phase::Checking => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Checking for updates…");
                });
            }
            Phase::UpToDate => {
                let text = format!("{}  Peek {} is the latest version", icons::CHECK_CIRCLE, logo::VERSION);
                ui.label(RichText::new(text).color(theme::OK));
            }
            Phase::CheckFailed(e) => {
                let text = format!("{}  Could not check for updates", icons::WARNING);
                ui.label(RichText::new(text).color(theme::WARN));
                ui.label(RichText::new(e).small().weak());
            }
            Phase::Available => {
                let kind = self.updater.kind();
                let (advice, command) = kind.advice();
                let text = format!("{}  Peek {version} is available", icons::ARROW_CIRCLE_UP);
                ui.label(RichText::new(text).color(theme::accent(ui)).strong());
                ui.label(RichText::new(advice).small().weak());
                if let Some(command) = command {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(command).monospace());
                        if widgets::icon_button_sized(ui, icons::COPY, "Copy the command", 22.0, None).clicked() {
                            ui.ctx().copy_text(command.to_string());
                        }
                    });
                }
                ui.add_space(2.0);
                ui.horizontal(|ui| {
                    if let Some(label) = kind.action()
                        && widgets::primary_button(ui, label, Vec2::new(170.0, 30.0)).clicked()
                    {
                        self.begin_update(&ctx);
                    }
                    release_page(ui);
                });
            }
            Phase::Installing => {
                let mut cancel = false;
                if let Some(p) = self.updater.progress() {
                    let (done, total) = p.bytes();
                    let (label, f) = match p.stage() {
                        _ if p.cancelled() => ("Cancelling…".to_string(), 0.0),
                        Stage::Checking => ("Looking up the latest release…".to_string(), 0.0),
                        Stage::Downloading => {
                            (format!("Downloading Peek {version}"), done as f32 / total.max(1) as f32)
                        }
                        Stage::Verifying => ("Checking the download…".to_string(), 1.0),
                        Stage::Installing => (format!("Installing Peek {version}…"), 1.0),
                    };
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(label).font(theme::semibold(13.5)));
                        if p.stage() == Stage::Downloading && total > 0 {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let text = format!("{} of {}", util::human_bytes(done), util::human_bytes(total));
                                ui.label(RichText::new(text).small().weak());
                            });
                        }
                    });
                    ui.add(egui::ProgressBar::new(f.clamp(0.0, 1.0)).desired_height(6.0).fill(theme::accent(ui)));
                    ui.add_space(2.0);
                    // Once the new version is being put in place there is nothing left to stop.
                    if !p.cancelled() && p.stage() != Stage::Installing {
                        cancel = widgets::secondary_button(ui, "Cancel", Vec2::new(72.0, 26.0)).clicked();
                    }
                }
                if cancel {
                    self.updater.cancel();
                }
            }
            Phase::Ready => {
                let text = format!("{}  Peek {version} is ready", icons::CHECK_CIRCLE);
                ui.label(RichText::new(text).color(theme::OK).strong());
                ui.label(RichText::new("Restart Peek to finish the update.").small().weak());
                if widgets::primary_button(ui, "Restart now", Vec2::new(130.0, 30.0)).clicked() {
                    if self.restart_interrupts().is_some() {
                        self.update_confirm = Some(UpdateConfirm::Restart);
                    } else {
                        self.restart_for_update(&ctx);
                    }
                }
            }
            Phase::Opened => {
                let text = format!("{}  Peek {version} is downloaded and checked", icons::CHECK_CIRCLE);
                ui.label(RichText::new(text).color(theme::OK).strong());
                ui.label(
                    RichText::new("Its disk image is open. Quit Peek, then drag the new Peek to Applications.")
                        .small()
                        .weak(),
                );
            }
            Phase::Failed(e) => {
                let text = format!("{}  The update was not installed", icons::WARNING);
                ui.label(RichText::new(text).color(theme::DANGER).strong());
                ui.label(RichText::new(e).small());
                ui.horizontal(|ui| {
                    if ui.button("Try again").clicked() {
                        self.begin_update(&ctx);
                    }
                    release_page(ui);
                });
            }
        }
        ui.horizontal(|ui| {
            let idle = !self.updater.busy() && phase != Phase::Ready;
            let button = egui::Button::new(format!("{}  Check for updates", icons::ARROW_CLOCKWISE));
            if ui.add_enabled(idle, button).clicked() {
                self.updater.check(true, Self::update_notify(&ctx));
            }
            let last = match self.store.settings.last_update_check {
                Some(t) => format!("Last checked {}", util::ago(t)),
                None => "Not checked yet".to_string(),
            };
            ui.label(RichText::new(last).small().weak());
        });
    }

    fn open_editor(&mut self, id: Option<Uuid>) {
        let (profile, is_new) = match id.and_then(|id| self.store.library.get(id)) {
            Some(p) => (p.clone(), false),
            None => (Profile::new(Endpoint::new(Protocol::Rdp, "")), true),
        };
        let address =
            if is_new { String::new() } else { format!("{}:{}", profile.endpoint.host, profile.endpoint.port) };
        let has_saved_password = !is_new && Vault::get(&vault_key(&profile.endpoint)).is_some();
        self.editor = Some(Editor {
            user: profile.endpoint.username.clone().unwrap_or_default(),
            address,
            password: String::new(),
            has_saved_password,
            is_new,
            error: None,
            tab: 0,
            custom_size: matches!(profile.options.resolution, Resolution::Fixed { width, height } if !Resolution::PRESETS.contains(&(width, height))),
            profile,
        });
    }

    // ------------------------------------------------------------------ ui parts

    /// Custom title bar: logo, tabs, a drag area, quick connect, settings and
    /// the window buttons. Dragging the empty space moves the window (with
    /// Windows snapping); double-click maximizes.
    fn top_bar(&mut self, ui: &mut egui::Ui, frame: &eframe::Frame) {
        let ctx = ui.ctx().clone();
        let mut close = None;
        let mut toggle_audio = None;
        let mut cmd = None;
        let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        let height = 44.0;
        egui::Panel::top("topbar")
            .exact_size(height)
            .frame(egui::Frame::new().fill(ui.visuals().panel_fill).inner_margin(egui::Margin {
                left: 10,
                right: 0,
                top: 0,
                bottom: 0,
            }))
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    // macOS: the native traffic lights sit at the left end of the bar.
                    if cfg!(target_os = "macos") {
                        frame.set_traffic_lights_position(&ctx, egui::Rangef::new(0.0, height), 14.0);
                        ui.add_space(MAC_TRAFFIC_LIGHTS_WIDTH);
                    }
                    let (rect, logo) = ui.allocate_exact_size(Vec2::splat(24.0), egui::Sense::click());
                    let hover = ui.ctx().animate_bool_with_time(logo.id, logo.hovered(), 0.12);
                    let r = rect.expand(hover);
                    ui.painter().image(
                        self.logo.id(),
                        r,
                        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                        Color32::WHITE,
                    );
                    let tip = format!("Peek {}  ·  {}", logo::VERSION, logo::short_commit());
                    if logo.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tip).clicked() {
                        cmd = Some(Command::About);
                    }
                    ui.add_space(8.0);
                    let tip = if self.store.settings.sidebar_open { "Hide connections" } else { "Show connections" };
                    if widgets::icon_button(ui, icons::SIDEBAR_SIMPLE, tip).clicked() {
                        cmd = Some(Command::ToggleSidebar);
                    }
                    ui.add_space(4.0);
                    if widgets::nav_chip(ui, egui::Id::unique("tab-home"), icons::HOUSE, "Home", self.active.is_none())
                        .clicked()
                    {
                        self.active = None;
                    }
                    for (i, tab) in self.tabs.iter().enumerate() {
                        let (dot, key, audio) = match tab {
                            Tab::Session(s) => (s.status_color(), s.id, s.audio_indicator()),
                            Tab::Player(_) => (theme::accent(ui), u64::MAX - i as u64, None),
                        };
                        let out = widgets::tab_chip(
                            ui,
                            egui::Id::unique(("tab", key)),
                            tab.title(),
                            dot,
                            self.active == Some(i),
                            audio,
                        );
                        if out.toggle_audio {
                            toggle_audio = Some(i);
                        }
                        if out.clicked {
                            self.active = Some(i);
                        }
                        if out.close {
                            close = Some(i);
                        }
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        let size = Vec2::new(46.0, height);
                        // On macOS the traffic lights close, minimize and zoom.
                        if !cfg!(target_os = "macos") {
                            if widgets::window_button(ui, widgets::WindowButton::Close, size)
                                .on_hover_text("Close")
                                .clicked()
                            {
                                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                            }
                            let (kind, tip) = if maximized {
                                (widgets::WindowButton::Restore, "Restore")
                            } else {
                                (widgets::WindowButton::Maximize, "Maximize")
                            };
                            if widgets::window_button(ui, kind, size).on_hover_text(tip).clicked() {
                                ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
                            }
                            if widgets::window_button(ui, widgets::WindowButton::Minimize, size)
                                .on_hover_text("Minimize")
                                .clicked()
                            {
                                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                            }
                        }
                        ui.add_space(10.0);
                        ui.spacing_mut().item_spacing.x = 6.0;
                        if widgets::nav_chip(
                            ui,
                            egui::Id::unique("settings-chip"),
                            icons::GEAR,
                            "Settings",
                            self.settings_open,
                        )
                        .on_hover_text(format!("Settings ({},)", util::CMD))
                        .clicked()
                        {
                            cmd = Some(Command::Settings);
                        }
                        let (rect, _) = ui.allocate_exact_size(Vec2::new(260.0, 30.0), egui::Sense::hover());
                        let resp = ui
                            .scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
                                widgets::search_field(
                                    ui,
                                    &mut self.quick,
                                    icons::LIGHTNING,
                                    &format!("Connect to…   {}L", util::CMD),
                                    egui::Id::unique("quick-top"),
                                    13.0,
                                    30.0,
                                )
                            })
                            .inner;
                        if self.focus_quick && self.active.is_some() {
                            resp.request_focus();
                            self.focus_quick = false;
                        }
                        if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) && !self.quick.trim().is_empty()
                        {
                            cmd = Some(Command::QuickConnect(self.quick.clone()));
                        }
                        // Whatever is left between the tabs and the controls moves the window.
                        let rest = ui.available_rect_before_wrap();
                        if rest.width() > 4.0 {
                            let drag =
                                ui.interact(rest, egui::Id::unique("titlebar-drag"), egui::Sense::click_and_drag());
                            if drag.double_clicked() {
                                ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
                            } else if drag.drag_started_by(egui::PointerButton::Primary) {
                                ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                            }
                        }
                    });
                });
            });
        if let Some(Tab::Session(s)) = toggle_audio.and_then(|i| self.tabs.get_mut(i)) {
            s.toggle_mute();
        }
        // The speaker indicator follows the sound; look again shortly.
        if self.tabs.iter().any(|t| matches!(t, Tab::Session(s) if s.audio_indicator() == Some(false))) {
            ctx.request_repaint_after(std::time::Duration::from_millis(400));
        }
        if let Some(i) = close {
            self.close_tab(i);
        }
        if let Some(c) = cmd {
            self.run_command(&ctx, c);
        }
    }

    /// Without native decorations the edges resize the window: hover shows the
    /// resize cursor, a press hands the drag to the OS.
    fn edge_resize(&self, ctx: &egui::Context) {
        if self.fullscreen || ctx.input(|i| i.viewport().maximized.unwrap_or(false)) {
            return;
        }
        let Some(pos) = ctx.input(|i| i.pointer.latest_pos()) else { return };
        let r = ctx.content_rect();
        let m = 5.0;
        let (l, rt, t, b) =
            (pos.x <= r.left() + m, pos.x >= r.right() - m, pos.y <= r.top() + m, pos.y >= r.bottom() - m);
        use egui::{CursorIcon as C, ResizeDirection as D};
        let (dir, icon) = match (l, rt, t, b) {
            (true, _, true, _) => (D::NorthWest, C::ResizeNwSe),
            (_, true, true, _) => (D::NorthEast, C::ResizeNeSw),
            (true, _, _, true) => (D::SouthWest, C::ResizeNeSw),
            (_, true, _, true) => (D::SouthEast, C::ResizeNwSe),
            (true, ..) => (D::West, C::ResizeHorizontal),
            (_, true, ..) => (D::East, C::ResizeHorizontal),
            (_, _, true, _) => (D::North, C::ResizeVertical),
            (_, _, _, true) => (D::South, C::ResizeVertical),
            _ => return,
        };
        ctx.set_cursor_icon(icon);
        if ctx.input(|i| i.pointer.primary_pressed()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(dir));
        }
    }

    fn about_window(&mut self, ctx: &egui::Context) {
        if !self.about_open {
            return;
        }
        let mut open = true;
        let mut copied = None;
        let facts = about_facts(&self.store.paths.config);
        egui::Window::new("About Peek")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .title_bar(false)
            .fixed_size([440.0, 0.0])
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.add(egui::Image::new((self.logo.id(), Vec2::splat(72.0))));
                    ui.add_space(8.0);
                    ui.vertical(|ui| {
                        ui.add_space(4.0);
                        ui.label(RichText::new("Peek").font(theme::semibold(24.0)).strong());
                        ui.label(RichText::new(format!("Version {}", logo::VERSION)).weak());
                        ui.label(RichText::new("Fast, quiet remote desktop").small().weak());
                    });
                });
                ui.add_space(12.0);
                egui::Grid::new("about-grid").num_columns(2).spacing([16.0, 6.0]).show(ui, |ui| {
                    // The version is in the header.
                    for (k, v) in facts.iter().skip(1) {
                        ui.label(RichText::new(*k).weak());
                        ui.add(egui::Label::new(v.as_str()).truncate());
                        ui.end_row();
                    }
                });
                if logo::COMMIT.ends_with("-dirty") {
                    ui.add_space(6.0);
                    ui.label(RichText::new("Built with uncommitted changes.").small().color(theme::WARN));
                }
                ui.add_space(10.0);
                ui.label(RichText::new("Free software under the MIT or Apache 2.0 license, at your choice.").small().weak());
                ui.label(
                    RichText::new("RDP by IronRDP · UI by egui · icons by Phosphor (MIT). Peek's VNC client, recorder and widgets are its own.")
                        .small()
                        .weak(),
                );
                ui.add_space(10.0);
                self.update_panel(ui);
                ui.add_space(12.0);
                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                    if widgets::primary_button(ui, "Close", Vec2::new(96.0, 30.0)).clicked() {
                        self.about_open = false;
                    }
                    if widgets::secondary_button(ui, "Copy info", Vec2::new(96.0, 30.0))
                        .on_hover_text("These facts as text, for a bug report.")
                        .clicked()
                    {
                        ui.ctx().copy_text(about_copy_text(&facts));
                        copied = Some(());
                    }
                });
                ui.add_space(4.0);
            });
        if !open || ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.about_open = false;
        }
        if copied.is_some() {
            self.toast("Info copied", ToastKind::Success);
        }
    }

    /// Status dot for a saved connection with an open session.
    fn profile_status(&self, id: Uuid) -> Option<Color32> {
        self.tabs.iter().find_map(|t| match t {
            Tab::Session(s) if s.profile_id == Some(id) && s.is_live() => Some(s.status_color()),
            _ => None,
        })
    }

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let mut open = self.store.settings.sidebar_open;
        let mut cmd = None;
        let mut edit = None;
        let mut toggle_fav = None;
        let mut wake = None;
        let mut delete = None;
        egui::Panel::left("library")
            .default_size(272.0)
            .min_size(220.0)
            .frame(egui::Frame::new().fill(ui.visuals().window_fill).inner_margin(egui::Margin {
                left: 10,
                right: 10,
                top: 12,
                bottom: 8,
            }))
            .show_collapsible(ui, &mut open, |ui| {
                let total = self.store.library.profiles.len();
                ui.horizontal(|ui| {
                    ui.add_space(4.0);
                    ui.label(RichText::new("Connections").font(theme::semibold(15.0)).strong());
                    if total > 0 {
                        ui.label(RichText::new(total.to_string()).size(12.0).weak());
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if widgets::icon_button(ui, icons::PLUS, &format!("New connection ({}N)", util::CMD)).clicked()
                        {
                            cmd = Some(Command::NewConnection);
                        }
                    });
                });
                ui.add_space(6.0);
                let search = widgets::search_field(
                    ui,
                    &mut self.search,
                    icons::MAGNIFYING_GLASS,
                    "Search",
                    egui::Id::unique("library-search"),
                    13.0,
                    32.0,
                );
                ui.add_space(8.0);

                let results: Vec<Profile> = self.store.library.search(&self.search).into_iter().cloned().collect();
                let favorites: Vec<&Profile> = results.iter().filter(|p| p.favorite).collect();
                let mut sections: Vec<(String, Vec<&Profile>)> = Vec::new();
                if !favorites.is_empty() && self.search.is_empty() {
                    sections.push(("Favorites".to_string(), favorites));
                }
                for p in &results {
                    let g = if p.group.is_empty() { "Connections".to_string() } else { p.group.clone() };
                    match sections.iter_mut().find(|(name, _)| *name == g) {
                        Some((_, v)) => v.push(p),
                        None => sections.push((g, vec![p])),
                    }
                }

                // Keyboard: arrows move through the list while searching, Enter connects.
                let order: Vec<Uuid> = sections.iter().flat_map(|(_, v)| v.iter().map(|p| p.id)).collect();
                if search.has_focus() && !order.is_empty() {
                    let pos = self.selected.and_then(|s| order.iter().position(|&x| x == s));
                    let (down, up) = ui.input(|i| (i.key_pressed(Key::ArrowDown), i.key_pressed(Key::ArrowUp)));
                    if down {
                        self.selected = Some(order[pos.map_or(0, |p| (p + 1).min(order.len() - 1))]);
                    } else if up {
                        self.selected = Some(order[pos.map_or(0, |p| p.saturating_sub(1))]);
                    }
                }
                if search.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    let target = self.selected.filter(|s| order.contains(s)).or(order.first().copied());
                    if let Some(id) = target {
                        cmd = Some(Command::Connect(id));
                    }
                }

                let footer_h = 40.0;
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .max_height((ui.available_height() - footer_h).max(60.0))
                    .show(ui, |ui| {
                        if results.is_empty() {
                            ui.add_space(28.0);
                            ui.vertical_centered(|ui| {
                                let (icon, line1, line2) = if self.search.is_empty() {
                                    (
                                        icons::PLUGS_CONNECTED,
                                        "No saved connections",
                                        "Connect to a computer and it is saved here.",
                                    )
                                } else {
                                    (icons::MAGNIFYING_GLASS, "Nothing matches", "Try a host name, user or group.")
                                };
                                ui.label(RichText::new(icon).size(30.0).weak());
                                ui.add_space(4.0);
                                ui.label(RichText::new(line1).strong());
                                ui.label(RichText::new(line2).small().weak());
                                if self.search.is_empty() {
                                    ui.add_space(10.0);
                                    if widgets::ghost_button(ui, icons::PLUS, "New connection").clicked() {
                                        cmd = Some(Command::NewConnection);
                                    }
                                }
                            });
                        }
                        let multi = sections.len() > 1;
                        for (si, (name, items)) in sections.iter().enumerate() {
                            let id = ui.make_persistent_id(("section", name));
                            let mut body = |ui: &mut egui::Ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                for p in items {
                                    let host = if p.endpoint.port == p.endpoint.protocol.default_port() {
                                        p.endpoint.host.clone()
                                    } else {
                                        p.endpoint.socket_addr()
                                    };
                                    let sub = match &p.endpoint.username {
                                        Some(u) => format!("{u}  ·  {host}"),
                                        None => host,
                                    };
                                    let row = widgets::connection_row(
                                        ui,
                                        widgets::RowContent {
                                            id: egui::Id::unique(("row", si, p.id)),
                                            protocol: p.endpoint.protocol,
                                            title: &p.name,
                                            subtitle: &sub,
                                            favorite: p.favorite,
                                            status: self.profile_status(p.id),
                                            selected: self.selected == Some(p.id),
                                        },
                                    );
                                    if row.response.clicked() {
                                        self.selected = Some(p.id);
                                    }
                                    if row.response.double_clicked() || row.connect {
                                        cmd = Some(Command::Connect(p.id));
                                    }
                                    if row.toggle_favorite {
                                        toggle_fav = Some(p.id);
                                    }
                                    let mut popup = egui::Popup::context_menu(&row.response);
                                    if row.menu {
                                        popup = popup.open_memory(Some(egui::SetOpenCommand::Bool(true)));
                                    }
                                    popup.show(|ui| {
                                        ui.set_min_width(190.0);
                                        if ui.button(format!("{}  Connect", icons::PLAY)).clicked() {
                                            cmd = Some(Command::Connect(p.id));
                                        }
                                        if ui.button(format!("{}  Edit…", icons::PENCIL_SIMPLE)).clicked() {
                                            edit = Some(p.id);
                                        }
                                        let fav = if p.favorite { "Remove from favorites" } else { "Add to favorites" };
                                        if ui.button(format!("{}  {fav}", icons::STAR)).clicked() {
                                            toggle_fav = Some(p.id);
                                        }
                                        if let Some(mac) = &p.mac
                                            && ui.button(format!("{}  Wake up (Wake-on-LAN)", icons::POWER)).clicked()
                                        {
                                            wake = Some(mac.clone());
                                        }
                                        ui.separator();
                                        if ui
                                            .button(
                                                RichText::new(format!("{}  Delete…", icons::TRASH))
                                                    .color(theme::DANGER),
                                            )
                                            .clicked()
                                        {
                                            delete = Some(p.id);
                                        }
                                    });
                                }
                            };
                            if multi {
                                let mut state = widgets::section_header(ui, id, name, items.len());
                                state.show_body_unindented(ui, |ui| body(ui));
                                ui.add_space(6.0);
                            } else {
                                body(ui);
                            }
                        }
                    });
                ui.separator();
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    if widgets::nav_chip(
                        ui,
                        egui::Id::unique("side-settings"),
                        icons::GEAR,
                        "Settings",
                        self.settings_open,
                    )
                    .on_hover_text(format!("{},", util::CMD))
                    .clicked()
                    {
                        cmd = Some(Command::Settings);
                    }
                    if widgets::nav_chip(ui, egui::Id::unique("side-about"), icons::INFO, "About", self.about_open)
                        .clicked()
                    {
                        cmd = Some(Command::About);
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new(logo::short_commit()).size(10.5).monospace().weak())
                            .on_hover_text(logo::version_line());
                    });
                });
            });
        if open != self.store.settings.sidebar_open {
            self.store.settings.sidebar_open = open;
            self.save_settings();
        }
        if delete.is_some() {
            self.confirm_delete = delete;
        }
        if let Some(id) = toggle_fav {
            if let Some(p) = self.store.library.get_mut(id) {
                p.favorite = !p.favorite;
            }
            self.save_library();
        }
        if let Some(mac) = wake {
            match wake_on_lan(&mac) {
                Ok(()) => self.toast("Wake-on-LAN packet sent", ToastKind::Success),
                Err(e) => self.toast(format!("Wake-on-LAN failed: {e}"), ToastKind::Warning),
            }
        }
        if let Some(id) = edit {
            self.open_editor(Some(id));
        }
        if let Some(c) = cmd {
            self.run_command(&ctx, c);
        }
    }

    fn home(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let mut cmd = None;
        let full = ui.max_rect();
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            let width = ui.available_width().min(780.0) - 32.0;
            let margin = (ui.available_width() - width) / 2.0;
            let top = ui.ctx().content_rect().height() * 0.11;
            widgets::glow(ui, egui::pos2(full.center().x, full.top() + top + 60.0), width * 0.55);
            ui.horizontal(|ui| {
                ui.add_space(margin);
                ui.vertical(|ui| {
                    ui.set_width(width);
                    ui.add_space(top);
                    ui.label(RichText::new("Peek").font(theme::semibold(36.0)).strong());
                    ui.label(RichText::new("Connect to a computer by name, address or URL.").size(14.5).weak());
                    ui.add_space(16.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        let (rect, _) = ui.allocate_exact_size(Vec2::new(width - 130.0, 46.0), egui::Sense::hover());
                        let resp = ui
                            .scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
                                widgets::search_field(
                                    ui,
                                    &mut self.quick,
                                    icons::PLUGS_CONNECTED,
                                    "server01   ·   alice@10.0.0.5   ·   vnc://pi.local:1",
                                    egui::Id::unique("quick-home"),
                                    16.0,
                                    46.0,
                                )
                            })
                            .inner;
                        if self.focus_quick {
                            resp.request_focus();
                            self.focus_quick = false;
                        }
                        let go = widgets::primary_button(ui, "Connect", Vec2::new(120.0, 46.0));
                        let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                        if (go.clicked() || enter) && !self.quick.trim().is_empty() {
                            cmd = Some(Command::QuickConnect(self.quick.clone()));
                        }
                    });
                    ui.add_space(4.0);
                    match &self.quick_error {
                        Some(e) => {
                            ui.colored_label(theme::DANGER, format!("{}  {e}", icons::WARNING));
                        }
                        None => match Endpoint::parse(&self.quick) {
                            Ok(e) if !self.quick.trim().is_empty() => {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(e.protocol.label())
                                            .small()
                                            .strong()
                                            .color(widgets::protocol_color(e.protocol)),
                                    );
                                    let user = e.username.as_deref().map(|u| format!(" as {u}")).unwrap_or_default();
                                    ui.label(RichText::new(format!("{}:{}{user}", e.host, e.port)).small().weak());
                                });
                            }
                            _ => {
                                ui.label(" ");
                            }
                        },
                    }

                    // Open sessions with live thumbnails.
                    let live: Vec<LiveTab> = self
                        .tabs
                        .iter()
                        .enumerate()
                        .filter_map(|(i, t)| match t {
                            Tab::Session(s) => Some((i, s.title.clone(), s.texture_id(), s.status_color())),
                            _ => None,
                        })
                        .collect();
                    if !live.is_empty() {
                        ui.add_space(26.0);
                        widgets::caption(ui, "Open sessions");
                        ui.add_space(6.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = Vec2::new(14.0, 14.0);
                            for (i, title, tex, color) in live {
                                let size = Vec2::new(244.0, 160.0);
                                let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
                                let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                                let t = ui.ctx().animate_bool_with_time(resp.id.with("hover"), resp.hovered(), 0.12);
                                let card = rect.translate(Vec2::new(0.0, -2.0 * t));
                                let p = ui.painter();
                                let shadow = egui::Shadow {
                                    offset: [0, (3.0 + 4.0 * t) as i8],
                                    blur: (8.0 + 12.0 * t) as u8,
                                    spread: 0,
                                    color: Color32::from_black_alpha((50.0 + 50.0 * t) as u8),
                                };
                                p.add(shadow.as_shape(card, egui::CornerRadius::same(10)));
                                p.rect_filled(card, 10.0, theme::canvas(ui.visuals().dark_mode));
                                let screen = egui::Rect::from_min_max(
                                    card.min + Vec2::splat(8.0),
                                    card.max - Vec2::new(8.0, 30.0),
                                );
                                if let Some((id, remote)) = tex {
                                    let k = (screen.width() / remote.x).min(screen.height() / remote.y);
                                    let r = egui::Rect::from_center_size(screen.center(), remote * k);
                                    p.image(
                                        id,
                                        r,
                                        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                                        Color32::WHITE,
                                    );
                                } else {
                                    p.text(
                                        screen.center(),
                                        egui::Align2::CENTER_CENTER,
                                        icons::MONITOR,
                                        egui::FontId::proportional(28.0),
                                        Color32::from_gray(80),
                                    );
                                }
                                p.circle_filled(egui::pos2(card.left() + 16.0, card.bottom() - 15.0), 3.5, color);
                                let g = widgets::elided(
                                    ui,
                                    &title,
                                    egui::FontId::proportional(13.0),
                                    Color32::from_gray(228),
                                    card.width() - 40.0,
                                );
                                p.galley(
                                    egui::pos2(card.left() + 26.0, card.bottom() - 15.0 - g.size().y / 2.0),
                                    g,
                                    Color32::from_gray(228),
                                );
                                p.rect_stroke(
                                    card,
                                    10.0,
                                    egui::Stroke::new(1.5, theme::accent(ui).gamma_multiply(t)),
                                    egui::StrokeKind::Inside,
                                );
                                if resp.clicked() {
                                    self.active = Some(i);
                                }
                            }
                        });
                    }

                    let recent: Vec<Profile> = self.store.library.recent(6).into_iter().cloned().collect();
                    if !recent.is_empty() {
                        ui.add_space(26.0);
                        widgets::caption(ui, "Recent");
                        ui.add_space(6.0);
                        let cols = if width > 640.0 {
                            3
                        } else if width > 420.0 {
                            2
                        } else {
                            1
                        };
                        let gap = 12.0;
                        let card_w = (width - gap * (cols as f32 - 1.0)) / cols as f32;
                        for chunk in recent.chunks(cols) {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = gap;
                                for p in chunk {
                                    let sub = p
                                        .endpoint
                                        .username
                                        .as_deref()
                                        .map(|u| format!("{u} · {}", p.endpoint.host))
                                        .unwrap_or_else(|| p.endpoint.host.clone());
                                    let meta = p.last_used.map(util::ago).unwrap_or_default();
                                    let card = widgets::connection_card(
                                        ui,
                                        egui::Id::unique(("recent", p.id)),
                                        Vec2::new(card_w, 74.0),
                                        p.endpoint.protocol,
                                        &p.name,
                                        &sub,
                                        &meta,
                                        self.profile_status(p.id),
                                    );
                                    if card.clicked() {
                                        cmd = Some(Command::Connect(p.id));
                                    }
                                }
                            });
                            ui.add_space(gap - ui.spacing().item_spacing.y);
                        }
                    }

                    ui.add_space(24.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        if widgets::ghost_button(ui, icons::PLUS, "New connection").clicked() {
                            cmd = Some(Command::NewConnection);
                        }
                        if widgets::ghost_button(ui, icons::FILM_STRIP, "Open recording…").clicked() {
                            cmd = Some(Command::OpenRecording);
                        }
                        if widgets::ghost_button(ui, icons::FOLDER_OPEN, "Recordings folder").clicked() {
                            cmd = Some(Command::OpenRecordingsFolder);
                        }
                    });
                    ui.add_space(18.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 18.0;
                        widgets::shortcut_hint(ui, &["Ctrl", "K"], "Commands");
                        widgets::shortcut_hint(ui, &["Ctrl", "L"], "Connect");
                        widgets::shortcut_hint(ui, &["Ctrl", "Alt", "Enter"], "Full screen");
                        ui.label(RichText::new("Drop .rdp files to import").size(12.0).weak());
                    });
                    ui.add_space(24.0);
                });
            });
        });
        if let Some(c) = cmd {
            self.run_command(&ctx, c);
        }
    }

    fn editor_window(&mut self, ctx: &egui::Context) {
        let groups: Vec<String> = {
            let mut g: Vec<String> =
                self.store.library.profiles.iter().map(|p| p.group.clone()).filter(|g| !g.is_empty()).collect();
            g.sort_by_key(|s| s.to_lowercase());
            g.dedup();
            g
        };
        let Some(ed) = &mut self.editor else { return };
        let mut save = false;
        let mut connect = false;
        let mut cancel = false;
        let width = 560.0;
        let label_w = 120.0;
        let field_w = width - label_w - 64.0;
        let modal = egui::Modal::new(egui::Id::unique("connection-editor"))
            .backdrop_color(Color32::from_black_alpha(120))
            .frame(egui::Frame::window(&ctx.global_style()).inner_margin(egui::Margin::same(0)).corner_radius(12))
            .show(ctx, |ui| {
                ui.set_width(width);
                let parsed = Endpoint::parse(&ed.address).ok();
                if let Some(e) = &parsed
                    && (ed.address.contains("://") || ed.address.contains(':'))
                {
                    ed.profile.endpoint.protocol = e.protocol;
                }
                let protocol = ed.profile.endpoint.protocol;

                // Header: what is being edited.
                egui::Frame::new().inner_margin(egui::Margin { left: 20, right: 12, top: 16, bottom: 6 }).show(
                    ui,
                    |ui| {
                        ui.horizontal(|ui| {
                            let (tile, _) = ui.allocate_exact_size(Vec2::splat(40.0), egui::Sense::hover());
                            widgets::protocol_tile(ui, tile, protocol, None, ui.visuals().window_fill);
                            ui.add_space(6.0);
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 1.0;
                                let title = if !ed.profile.name.trim().is_empty() {
                                    ed.profile.name.clone()
                                } else if ed.is_new {
                                    "New connection".into()
                                } else {
                                    parsed.as_ref().map(|e| e.host.clone()).unwrap_or_else(|| "Connection".into())
                                };
                                ui.label(RichText::new(title).font(theme::semibold(17.0)).strong());
                                let sub = match &parsed {
                                    Some(e) => format!("{} · {}:{}", e.protocol.label(), e.host, e.port),
                                    None => "Enter an address to begin".into(),
                                };
                                ui.label(RichText::new(sub).weak());
                            });
                            ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                                if widgets::icon_button(ui, icons::X, "Close (Esc)").clicked() {
                                    cancel = true;
                                }
                            });
                        });
                    },
                );

                // Tabs.
                let mut tabs = vec![(icons::PLUGS_CONNECTED, "General"), (icons::MONITOR, "Display")];
                if protocol == Protocol::Rdp {
                    tabs.push((icons::LIGHTNING, "Experience"));
                }
                tabs.push((icons::GEAR, "Options"));
                let options_tab = tabs.len() - 1;
                ed.tab = ed.tab.min(options_tab);
                egui::Frame::new().inner_margin(egui::Margin::symmetric(14, 0)).show(ui, |ui| {
                    widgets::tab_strip(ui, egui::Id::unique("editor-tabs"), &mut ed.tab, &tabs);
                });
                let tab_name = tabs[ed.tab].1;

                // Body at a fixed height, so switching tabs does not resize the dialog.
                egui::Frame::new().inner_margin(egui::Margin { left: 22, right: 22, top: 12, bottom: 8 }).show(
                    ui,
                    |ui| {
                        ui.set_min_height(318.0);
                        let row = |ui: &mut egui::Ui, label: &str| {
                            ui.allocate_ui_with_layout(
                                Vec2::new(label_w, 28.0),
                                Layout::right_to_left(Align::Center),
                                |ui| {
                                    ui.set_min_size(Vec2::new(label_w, 28.0));
                                    ui.label(RichText::new(label).color(ui.visuals().weak_text_color()));
                                },
                            );
                        };
                        egui::Grid::new(("editor-grid", tab_name))
                            .num_columns(2)
                            .spacing([10.0, 10.0])
                            .min_col_width(label_w)
                            .show(ui, |ui| match tab_name {
                                "General" => {
                                    row(ui, "Address");
                                    let a = ui.add(
                                        egui::TextEdit::singleline(&mut ed.address)
                                            .hint_text("host, host:port or rdp://…")
                                            .desired_width(field_w),
                                    );
                                    if ed.is_new
                                        && ed.address.is_empty()
                                        && !a.has_focus()
                                        && ui.memory(|m| m.focused().is_none())
                                    {
                                        a.request_focus();
                                    }
                                    ui.end_row();
                                    row(ui, "Protocol");
                                    widgets::segmented(
                                        ui,
                                        &mut ed.profile.endpoint.protocol,
                                        &[(Protocol::Rdp, "RDP"), (Protocol::Vnc, "VNC")],
                                    );
                                    ui.end_row();
                                    row(ui, "Name");
                                    let hint = parsed.as_ref().map(|e| e.host.clone()).unwrap_or_default();
                                    ui.add(
                                        egui::TextEdit::singleline(&mut ed.profile.name)
                                            .hint_text(hint)
                                            .desired_width(field_w),
                                    );
                                    ui.end_row();
                                    row(ui, "User name");
                                    ui.add(
                                        egui::TextEdit::singleline(&mut ed.user)
                                            .hint_text("DOMAIN\\user, user@domain or MicrosoftAccount\\you@outlook.com")
                                            .desired_width(field_w),
                                    );
                                    ui.end_row();
                                    row(ui, "Password");
                                    let hint = if ed.has_saved_password {
                                        "saved in the keychain (leave empty to keep)"
                                    } else {
                                        "optional, saved in the keychain"
                                    };
                                    ui.add(
                                        egui::TextEdit::singleline(&mut ed.password)
                                            .password(true)
                                            .hint_text(hint)
                                            .desired_width(field_w),
                                    );
                                    ui.end_row();
                                    row(ui, "Group");
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 4.0;
                                        ui.add(
                                            egui::TextEdit::singleline(&mut ed.profile.group)
                                                .hint_text("e.g. Office, Lab")
                                                .desired_width(field_w - 32.0),
                                        );
                                        if !groups.is_empty() {
                                            let b = widgets::icon_button(ui, icons::CARET_DOWN, "Existing groups");
                                            egui::Popup::menu(&b).show(|ui| {
                                                for g in &groups {
                                                    if ui.selectable_label(ed.profile.group == *g, g).clicked() {
                                                        ed.profile.group = g.clone();
                                                    }
                                                }
                                            });
                                        }
                                    });
                                    ui.end_row();
                                }
                                "Display" => {
                                    row(ui, "Screen size");
                                    resolution_picker(
                                        ui,
                                        &mut ed.profile.options.resolution,
                                        &mut ed.custom_size,
                                        protocol,
                                    );
                                    ui.end_row();
                                    row(ui, "Scaling");
                                    ui.vertical(|ui| {
                                        for m in ScaleMode::ALL {
                                            ui.radio_value(&mut ed.profile.options.scale, m, m.label());
                                        }
                                    });
                                    ui.end_row();
                                }
                                "Experience" => {
                                    experience_editor(ui, &mut ed.profile.options, label_w, field_w);
                                }
                                _ => {
                                    row(ui, "Session");
                                    ui.vertical(|ui| {
                                        ui.checkbox(
                                            &mut ed.profile.options.auto_reconnect,
                                            "Reconnect if the connection drops",
                                        );
                                        ui.checkbox(&mut ed.profile.options.view_only, "View only (send no input)");
                                        ui.checkbox(
                                            &mut ed.profile.options.auto_record,
                                            "Record every session automatically",
                                        );
                                    });
                                    ui.end_row();
                                    row(ui, "Redirect");
                                    ui.vertical(|ui| {
                                        ui.checkbox(&mut ed.profile.options.clipboard, "Clipboard");
                                        ui.checkbox(&mut ed.profile.options.audio, "Remote audio");
                                    });
                                    ui.end_row();
                                    row(ui, "MAC address");
                                    let mut mac = ed.profile.mac.clone().unwrap_or_default();
                                    ui.add(
                                        egui::TextEdit::singleline(&mut mac)
                                            .hint_text("for Wake-on-LAN, e.g. 00:11:22:33:44:55")
                                            .desired_width(field_w),
                                    );
                                    ed.profile.mac = (!mac.trim().is_empty()).then(|| mac.trim().to_string());
                                    ui.end_row();
                                    row(ui, "Notes");
                                    ui.add(
                                        egui::TextEdit::multiline(&mut ed.profile.notes)
                                            .hint_text("Anything worth remembering")
                                            .desired_rows(3)
                                            .desired_width(field_w),
                                    );
                                    ui.end_row();
                                }
                            });
                    },
                );

                // Footer.
                ui.add(egui::Separator::default().spacing(0.0));
                egui::Frame::new()
                    .inner_margin(egui::Margin::symmetric(20, 14))
                    .fill(ui.visuals().panel_fill.gamma_multiply(0.5))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            if let Some(e) = &ed.error {
                                ui.label(RichText::new(format!("{}  {e}", icons::WARNING)).color(theme::DANGER));
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                connect =
                                    widgets::primary_button(ui, "Save and connect", Vec2::new(150.0, 34.0)).clicked();
                                save = widgets::secondary_button(ui, "Save", Vec2::new(80.0, 34.0)).clicked();
                                cancel |= widgets::secondary_button(ui, "Cancel", Vec2::new(80.0, 34.0)).clicked();
                            });
                        });
                    });
            });
        let _ = modal;
        // Esc or the buttons close it; a stray click outside must not drop edits.
        let open = !ctx.input(|i| i.key_pressed(Key::Escape));
        if !open || cancel {
            self.editor = None;
            return;
        }
        if save || connect {
            let ed = self.editor.as_mut().expect("editor");
            let mut e = match Endpoint::parse(&ed.address) {
                Ok(e) => e,
                Err(err) => {
                    ed.error = Some(err.to_string());
                    return;
                }
            };
            if !ed.address.contains("://") {
                e.protocol = ed.profile.endpoint.protocol;
                if !ed.address.contains(':') || ed.address.starts_with('[') && !ed.address.contains("]:") {
                    e.port = e.protocol.default_port();
                }
            }
            e.username = (!ed.user.trim().is_empty()).then(|| ed.user.trim().to_string());
            ed.profile.endpoint = e;
            if ed.profile.name.trim().is_empty() {
                ed.profile.name = ed.profile.endpoint.host.clone();
            }
            if !ed.password.is_empty()
                && let Err(err) = Vault::set(&vault_key(&ed.profile.endpoint), &ed.password)
            {
                ed.error = Some(format!("Could not save the password: {err}"));
                return;
            }
            let profile = ed.profile.clone();
            self.editor = None;
            self.store.library.upsert(profile.clone());
            self.save_library();
            if connect {
                self.open_endpoint(ctx, profile.endpoint.clone(), Some(profile.id));
            }
        }
    }

    fn settings_window(&mut self, ctx: &egui::Context) {
        if !self.settings_open {
            return;
        }
        let mut open = true;
        let mut changed = false;
        let mut cmd = None;
        egui::Window::new("Settings")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(420.0)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                let s = &mut self.store.settings;
                ui.label(RichText::new("Appearance").strong());
                ui.horizontal(|ui| {
                    for (t, label) in [(Theme::System, "System"), (Theme::Dark, "Dark"), (Theme::Light, "Light")] {
                        if ui.selectable_value(&mut s.theme, t, label).changed() {
                            theme::apply_preference(ctx, t);
                            changed = true;
                        }
                    }
                });
                changed |= ui.checkbox(&mut s.show_stats, "Show connection statistics in new sessions").changed();
                changed |= ui
                    .checkbox(
                        &mut s.grab_keyboard,
                        "Send system keys (Windows key, Alt+Tab, Print Screen) to the remote computer",
                    )
                    .changed();
                changed |= ui
                    .checkbox(&mut s.toolbar.handle, "Show the session toolbar's handle at the edge of the screen")
                    .on_hover_text("Ctrl+Alt+Home shows and hides the toolbar either way.")
                    .changed();
                ui.add_space(8.0);
                ui.label(RichText::new("Recordings").strong());
                let dir =
                    self.store.settings.recordings_dir.clone().unwrap_or_else(|| self.store.paths.recordings.clone());
                ui.label(RichText::new(dir.display().to_string()).monospace().small());
                ui.horizontal(|ui| {
                    if ui.button("Change…").clicked()
                        && let Some(d) = rfd::FileDialog::new().set_directory(&dir).pick_folder()
                    {
                        self.store.settings.recordings_dir = Some(d);
                        changed = true;
                    }
                    if ui.button("Open folder").clicked() {
                        cmd = Some(Command::OpenRecordingsFolder);
                    }
                });
                ui.add_space(8.0);
                ui.label(RichText::new("Updates").strong());
                changed |= ui
                    .checkbox(&mut self.store.settings.check_updates, "Check for updates automatically")
                    .on_hover_text(
                        "Once a day, when Peek starts, it asks GitHub for the latest release. Nothing is downloaded until you choose to update.",
                    )
                    .changed();
                self.update_panel(ui);
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button(format!("{}  About Peek", icons::INFO)).clicked() {
                        cmd = Some(Command::About);
                    }
                    if let Some(dir) = util::log_dir()
                        && ui
                            .button(format!("{}  Log folder", icons::FOLDER_OPEN))
                            .on_hover_text(dir.display().to_string())
                            .clicked()
                    {
                        open_in_file_manager(&dir);
                    }
                    ui.label(
                        RichText::new(format!(
                            "{} · keyboard layout {:08X}",
                            logo::short_commit(),
                            self.keyboard_layout
                        ))
                        .small()
                        .weak(),
                    );
                });
            });
        if changed {
            self.save_settings();
        }
        if !open {
            self.settings_open = false;
        }
        if let Some(c) = cmd {
            self.run_command(ctx, c);
        }
    }

    fn palette_commands(&self, query: &str) -> Vec<(String, Command)> {
        let mut v: Vec<(String, Command)> = Vec::new();
        let q = query.trim();
        if !q.is_empty()
            && let Ok(e) = Endpoint::parse(q)
        {
            v.push((format!("Connect to {e}"), Command::QuickConnect(q.to_string())));
        }
        for p in self.store.library.search("") {
            v.push((format!("Connect: {} ({})", p.name, p.endpoint.host), Command::Connect(p.id)));
        }
        let mut statics = vec![
            ("New connection…".to_string(), Command::NewConnection),
            ("Home".into(), Command::Home),
            ("Open recording…".into(), Command::OpenRecording),
            ("Export recording to MP4…".into(), Command::ExportMp4),
            ("Import .rdp files…".into(), Command::ImportRdp),
            ("Open recordings folder".into(), Command::OpenRecordingsFolder),
            ("Toggle full screen".into(), Command::ToggleFullscreen),
            ("Toggle connections sidebar".into(), Command::ToggleSidebar),
            ("Settings".into(), Command::Settings),
            ("About Peek".into(), Command::About),
            ("Check for updates".into(), Command::CheckUpdates),
            ("Theme: dark".into(), Command::SetTheme(Theme::Dark)),
            ("Theme: light".into(), Command::SetTheme(Theme::Light)),
            ("Theme: follow system".into(), Command::SetTheme(Theme::System)),
        ];
        if self.active.is_some() {
            statics.push(("Close tab".into(), Command::CloseTab));
        }
        if matches!(self.active.and_then(|i| self.tabs.get(i)), Some(Tab::Session(_))) {
            statics.push(("Send Ctrl+Alt+Del".into(), Command::CtrlAltDel));
            statics.push(("Show or hide the session toolbar".into(), Command::ToggleToolbar));
            statics.push(("Start or stop recording".into(), Command::ToggleRecording));
        }
        v.extend(statics);
        let ql = q.to_lowercase();
        v.retain(|(label, c)| {
            matches!(c, Command::QuickConnect(_)) || ql.split_whitespace().all(|w| label.to_lowercase().contains(w))
        });
        v.truncate(12);
        v
    }

    fn palette_window(&mut self, ctx: &egui::Context) {
        let Some(mut pal) = self.palette.take() else { return };
        let items = self.palette_commands(&pal.query);
        let mut run = None;
        let mut close = ctx.input(|i| i.key_pressed(Key::Escape));
        if ctx.input(|i| i.key_pressed(Key::ArrowDown)) {
            pal.selected = (pal.selected + 1).min(items.len().saturating_sub(1));
        }
        if ctx.input(|i| i.key_pressed(Key::ArrowUp)) {
            pal.selected = pal.selected.saturating_sub(1);
        }
        let modal = egui::Modal::new(egui::Id::unique("palette")).show(ctx, |ui| {
            ui.set_width(520.0);
            let resp = ui.add(
                egui::TextEdit::singleline(&mut pal.query)
                    .hint_text("Type a command, connection or address")
                    .font(egui::FontId::proportional(16.0))
                    .desired_width(f32::INFINITY),
            );
            resp.request_focus();
            if resp.changed() {
                pal.selected = 0;
            }
            ui.add_space(4.0);
            for (i, (label, cmd)) in items.iter().enumerate() {
                let sel = i == pal.selected;
                if ui
                    .add(egui::Button::selectable(sel, label.as_str()).min_size(Vec2::new(ui.available_width(), 26.0)))
                    .clicked()
                {
                    run = Some(cmd.clone());
                }
            }
            if items.is_empty() {
                ui.label(RichText::new("No matches").weak());
            }
            if ui.input(|i| i.key_pressed(Key::Enter)) {
                run = items.get(pal.selected).map(|(_, c)| c.clone());
            }
        });
        if modal.should_close() {
            close = true;
        }
        if let Some(c) = run {
            self.run_command(ctx, c);
        } else if !close {
            self.palette = Some(pal);
        }
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        if let Some(id) = self.confirm_delete {
            let name = self.store.library.get(id).map(|p| p.name.clone()).unwrap_or_default();
            let mut decided = None;
            egui::Modal::new(egui::Id::unique("confirm-delete")).show(ctx, |ui| {
                ui.set_width(320.0);
                ui.label(RichText::new(format!("Delete \"{name}\"?")).strong());
                ui.label(RichText::new("The saved password is removed from the keychain too.").weak());
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button(RichText::new("Delete").color(theme::DANGER)).clicked() {
                        decided = Some(true);
                    }
                    if ui.button("Keep").clicked() {
                        decided = Some(false);
                    }
                });
            });
            match decided {
                Some(true) => {
                    if let Some(p) = self.store.library.remove(id) {
                        Vault::delete(&vault_key(&p.endpoint));
                    }
                    self.confirm_delete = None;
                    self.save_library();
                }
                Some(false) => self.confirm_delete = None,
                None => {}
            }
        }

        if let Some(confirm) = self.update_confirm {
            let version = self.updater.version().unwrap_or_default().to_string();
            let (title, go, wait) = match confirm {
                UpdateConfirm::Start => (format!("Update to Peek {version}?"), "Update and restart", "Not now"),
                UpdateConfirm::Restart => (format!("Peek {version} is ready"), "Restart now", "Later"),
            };
            let closes = match self.restart_interrupts() {
                Some(what) => format!("Peek restarts to finish the update. That {what}."),
                None => "Peek restarts to finish the update.".to_string(),
            };
            let mut decided = None;
            egui::Modal::new(egui::Id::unique("update-confirm")).show(ctx, |ui| {
                ui.set_width(380.0);
                ui.label(RichText::new(title).strong());
                ui.label(closes);
                if confirm == UpdateConfirm::Restart {
                    ui.label(RichText::new("Later keeps Peek open; restart from About or Settings.").weak());
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button(go).clicked() {
                        decided = Some(true);
                    }
                    if ui.button(wait).clicked() {
                        decided = Some(false);
                    }
                });
            });
            if let Some(go) = decided {
                self.update_confirm = None;
                match (go, confirm) {
                    (true, UpdateConfirm::Start) => {
                        self.restart_agreed = true;
                        self.updater.install(Self::update_notify(ctx));
                    }
                    (true, UpdateConfirm::Restart) => self.restart_for_update(ctx),
                    (false, _) => {}
                }
            }
        }

        if let Some(w) = &self.cert_warning {
            let mut decided = None;
            egui::Modal::new(egui::Id::unique("cert-warning")).show(ctx, |ui| {
                ui.set_width(460.0);
                ui.label(RichText::new(format!("{} The certificate of {} changed", icons::WARNING, w.endpoint.host)).strong().color(theme::WARN));
                ui.label("This happens when the server was reinstalled or its certificate renewed. It can also mean someone is intercepting the connection.");
                ui.add_space(6.0);
                ui.label(RichText::new("Previous").small().weak());
                ui.label(RichText::new(&w.previous).monospace().small());
                ui.label(RichText::new("Now").small().weak());
                ui.label(RichText::new(&w.current).monospace().small());
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Trust the new certificate").clicked() {
                        decided = Some(true);
                    }
                    if ui.button(RichText::new("Disconnect").color(theme::DANGER)).clicked() {
                        decided = Some(false);
                    }
                });
            });
            if let Some(trust) = decided {
                let w = self.cert_warning.take().expect("warning");
                if trust {
                    self.store.known_hosts.trust(&w.endpoint, &w.current);
                    let _ = self.store.save_known_hosts();
                } else if let Some(v) = self.session_mut(w.session) {
                    v.disconnect();
                    v.phase = Phase::Disconnected { reason: Some("Certificate not trusted".into()), error: true };
                }
            }
        }
    }

    fn toasts(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        self.toasts.retain(|t| t.until > now);
        if self.toasts.is_empty() {
            return;
        }
        egui::Area::new(egui::Id::unique("toasts"))
            .order(egui::Order::Tooltip)
            .anchor(egui::Align2::RIGHT_BOTTOM, Vec2::new(-16.0, -16.0))
            .show(ctx, |ui| {
                for t in &self.toasts {
                    let color = match t.kind {
                        ToastKind::Info => theme::accent(ui),
                        ToastKind::Success => theme::OK,
                        ToastKind::Warning => theme::WARN,
                    };
                    egui::Frame::popup(ui.style()).inner_margin(egui::vec2(12.0, 8.0)).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let (r, _) = ui.allocate_exact_size(Vec2::new(3.0, 16.0), egui::Sense::hover());
                            ui.painter().rect_filled(r, 1.0, color);
                            ui.label(&t.text);
                        });
                    });
                }
            });
        ctx.request_repaint_after(Duration::from_millis(250));
    }

    fn shortcuts(&mut self, ctx: &egui::Context) {
        let focused_session = self.any_session_focused();
        let text_focus = ctx.memory(|m| m.focused().is_some()) && !focused_session;
        if self.palette.is_some() || self.editor.is_some() {
            return;
        }
        if focused_session {
            return; // keys belong to the remote computer
        }
        let sc = |m: Modifiers, k: Key| KeyboardShortcut::new(m, k);
        let mut cmd = None;
        ctx.input_mut(|i| {
            if i.consume_shortcut(&sc(Modifiers::COMMAND, Key::K)) {
                cmd = Some(0);
            } else if i.consume_shortcut(&sc(Modifiers::COMMAND, Key::L)) {
                cmd = Some(1);
            } else if i.consume_shortcut(&sc(Modifiers::COMMAND, Key::N)) {
                cmd = Some(2);
            } else if i.consume_shortcut(&sc(Modifiers::COMMAND, Key::W)) {
                cmd = Some(3);
            } else if i.consume_shortcut(&sc(Modifiers::COMMAND, Key::T)) {
                cmd = Some(4);
            } else if i.consume_shortcut(&sc(Modifiers::NONE, Key::F11)) {
                cmd = Some(5);
            } else if i.consume_shortcut(&sc(Modifiers::COMMAND, Key::Tab))
                // On a Mac, Cmd+Tab belongs to the app switcher: Ctrl+Tab, as in Safari.
                || (cfg!(target_os = "macos") && i.consume_shortcut(&sc(Modifiers::CTRL, Key::Tab)))
            {
                cmd = Some(6);
            } else if i.consume_shortcut(&sc(Modifiers::COMMAND, Key::Comma)) {
                cmd = Some(7);
            } else if i.consume_shortcut(&sc(Modifiers::CTRL | Modifiers::ALT, Key::Home)) {
                cmd = Some(8);
            } else if !text_focus && self.fullscreen && i.consume_key(Modifiers::NONE, Key::Escape) {
                cmd = Some(5);
            }
        });
        match cmd {
            Some(0) => self.palette = Some(Palette { query: String::new(), selected: 0 }),
            Some(1) => self.focus_quick = true,
            Some(2) => self.open_editor(None),
            Some(3) => self.run_command(ctx, Command::CloseTab),
            Some(4) => {
                self.active = None;
                self.focus_quick = true;
            }
            Some(5) => self.set_fullscreen(ctx, !self.fullscreen),
            Some(7) => self.settings_open = true,
            Some(8) => self.run_command(ctx, Command::ToggleToolbar),
            Some(6) if !self.tabs.is_empty() => {
                self.active = Some(self.active.map_or(0, |a| (a + 1) % self.tabs.len()));
            }
            _ => {}
        }
    }
}

impl eframe::App for PeekApp {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        #[cfg(windows)]
        crate::util::window_background(frame, ui.ctx().global_style().visuals.panel_fill);
        let ctx = ui.ctx().clone();

        // Files double-clicked in Finder or dropped on the Dock icon.
        #[cfg(target_os = "macos")]
        for a in crate::macos::take_opened() {
            self.focus_quick = false;
            self.open_arg(&ctx, a);
        }

        // Backend events for every session, visible or not.
        let mut actions = Vec::new();
        for tab in &mut self.tabs {
            if let Tab::Session(s) = tab {
                let mut a = Vec::new();
                s.poll(&ctx, &mut a);
                actions.extend(a.into_iter().map(|x| (s.id, x)));
            }
        }
        for (id, a) in actions {
            self.handle_action(&ctx, id, a);
        }
        for tab in &mut self.tabs {
            if let Tab::Session(s) = tab
                && let Some(creds) = s.take_due_reconnect()
            {
                s.connect(&self.rt, &ctx, creds, self.desired_px, self.keyboard_layout);
            }
        }

        // Dropped recordings open in the player.
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).filter(|p| !p.as_os_str().is_empty()).collect()
        });
        for path in dropped {
            match path.extension().map(|e| e.to_string_lossy().to_lowercase()).as_deref() {
                Some("peekrec") => self.open_recording(path),
                Some("rdp") => self.import_rdp(&path),
                _ => self.toast("Drop .rdp files to import them, or .peekrec recordings to play them", ToastKind::Info),
            }
        }

        self.poll_updates(&ctx);
        self.shortcuts(&ctx);

        // Keyboard grab follows focus: only while Peek is in front and a
        // connected session has keyboard focus.
        let window_focused = ctx.input(|i| i.viewport().focused.unwrap_or(true));
        let grab_mode = match self.active.and_then(|i| self.tabs.get(i)) {
            Some(Tab::Session(s))
                if self.store.settings.grab_keyboard
                    && window_focused
                    && s.has_keyboard_focus()
                    && s.is_connected()
                    && !s.options.view_only =>
            {
                if s.endpoint.protocol == Protocol::Rdp {
                    GrabMode::All
                } else {
                    GrabMode::System
                }
            }
            _ => GrabMode::Off,
        };
        self.grab.set_mode(grab_mode);
        let grabbed = self.grab.drain();

        // Coming back to Peek: hand the current clipboard to the active session.
        if window_focused
            && !self.window_focused
            && let Some(clip) = util::read_clipboard()
            && let Some(s) = self.active_session_mut()
        {
            s.offer_clipboard(clip);
        }
        self.window_focused = window_focused;

        if !self.fullscreen {
            self.top_bar(ui, frame);
            self.sidebar(ui);
        }

        let mut view_actions = Vec::new();
        let mut view_id = 0;
        egui::CentralPanel::default().frame(egui::Frame::new().fill(ui.visuals().panel_fill)).show(ui, |ui| {
            let rect = ui.available_rect_before_wrap();
            let ppp = ui.ctx().pixels_per_point();
            self.desired_px = (((rect.width() * ppp) as u32) & !1, ((rect.height() * ppp) as u32) & !1);
            match self.active.and_then(|i| self.tabs.get_mut(i)) {
                Some(Tab::Session(s)) => {
                    view_id = s.id;
                    if self.last_shown != Some(s.id) && s.is_connected() {
                        s.take_focus();
                    }
                    s.show(ui, &grabbed, &mut self.store.settings.toolbar, &mut view_actions);
                }
                Some(Tab::Player(p)) => p.show(ui),
                None => self.home(ui),
            }
        });
        self.last_shown = (view_id != 0).then_some(view_id);
        for a in view_actions {
            self.handle_action(&ctx, view_id, a);
        }

        self.editor_window(&ctx);
        self.settings_window(&ctx);
        self.palette_window(&ctx);
        self.about_window(&ctx);
        self.dialogs(&ctx);
        self.toasts(&ctx);
        // The native macOS frame resizes the window and draws its edge itself.
        if !self.fullscreen && !cfg!(target_os = "macos") {
            self.edge_resize(&ctx);
            window_border(&ctx);
        }
    }

    fn on_exit(&mut self) {
        for t in &mut self.tabs {
            if let Tab::Session(s) = t {
                s.disconnect();
            }
        }
        let _ = self.store.save_settings();
    }
}
