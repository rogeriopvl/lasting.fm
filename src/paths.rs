//! Files and directories (spec/system.md §1).

use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;

/// `~/Library/Application Support/lasting.fm/`, created with mode 0700 if missing.
pub fn data_dir() -> io::Result<PathBuf> {
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .ok_or_else(|| io::Error::other("HOME is not set"))?;
    let dir = PathBuf::from(home).join("Library/Application Support/lasting.fm");
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)?;
    Ok(dir)
}
