//! Files and directories (spec/system.md §1).

use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;

pub const AGENT_LABEL: &str = "fm.lasting.agent";

pub fn home() -> io::Result<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other("HOME is not set"))
}

/// `~/Library/Application Support/lasting.fm/`, without creating it.
pub fn data_dir_path() -> io::Result<PathBuf> {
    Ok(home()?.join("Library/Application Support/lasting.fm"))
}

/// The data directory, created with mode 0700 if missing.
pub fn data_dir() -> io::Result<PathBuf> {
    let dir = data_dir_path()?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)?;
    Ok(dir)
}

/// `~/Library/Logs/lasting.fm/`
pub fn log_dir() -> io::Result<PathBuf> {
    Ok(home()?.join("Library/Logs/lasting.fm"))
}

pub fn log_file() -> io::Result<PathBuf> {
    Ok(log_dir()?.join("lasting.fm.log"))
}

/// `~/Library/LaunchAgents/fm.lasting.agent.plist`
pub fn agent_plist() -> io::Result<PathBuf> {
    Ok(home()?.join(format!("Library/LaunchAgents/{AGENT_LABEL}.plist")))
}

/// `gui/<uid>/fm.lasting.agent`, the agent's launchd service target.
pub fn agent_target() -> String {
    format!("{}/{AGENT_LABEL}", gui_domain())
}

/// `gui/<uid>`, the user's launchd domain.
pub fn gui_domain() -> String {
    // SAFETY: `getuid` cannot fail.
    format!("gui/{}", unsafe { libc::getuid() })
}
