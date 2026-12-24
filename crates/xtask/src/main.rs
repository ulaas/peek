//! Development tasks, run as `cargo xtask <task>` (alias in `.cargo/config.toml`).

use std::path::Path;
use std::process::{Command, ExitCode};

const USAGE: &str = "Usage: cargo xtask <task>

Tasks:
  install    Build Peek in release mode and install it into ~/.local/bin";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["install"] => install(),
        [] | ["help" | "-h" | "--help"] => {
            println!("{USAGE}");
            Ok(())
        }
        _ => Err(format!("unknown task: {}\n\n{USAGE}", args.join(" "))),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Same layout as a release install: the previous build stays next to the new one as `peek.old`.
fn install() -> Result<(), String> {
    let bin = std::env::home_dir().ok_or("no home directory")?.join(".local").join("bin");
    let file = |name: &str| format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let exe = bin.join(file("peek"));
    // Windows cannot replace a running program; say so before the long build, not after it.
    if cfg!(windows)
        && exe.exists()
        && let Err(e) = std::fs::OpenOptions::new().write(true).open(&exe)
    {
        return Err(format!("cannot replace {} ({e}). If Peek is running, close it and try again.", exe.display()));
    }

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let target = root.join("target");
    let status = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .args(["build", "--release", "--locked", "--package", "peek", "--target-dir"])
        .arg(&target)
        .current_dir(&root)
        .status()
        .map_err(|e| format!("could not run cargo: {e}"))?;
    if !status.success() {
        return Err("the build failed; nothing was installed".into());
    }

    // Copy under another name, then swap: a failed copy never leaves half a program.
    let new = bin.join(file("peek.new"));
    let swap = || {
        std::fs::create_dir_all(&bin)?;
        std::fs::copy(target.join("release").join(file("peek")), &new)?;
        if exe.exists() {
            std::fs::copy(&exe, bin.join(file("peek.old")))?;
        }
        std::fs::rename(&new, &exe)
    };
    swap().map_err(|e: std::io::Error| format!("could not install {}: {e}", exe.display()))?;
    println!("Installed {}", exe.display());
    Ok(())
}
