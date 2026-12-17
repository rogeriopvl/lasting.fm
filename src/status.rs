//! `status.json` (SYS-50): written by the worker whenever a field changes, never on a
//! timer, and read by `BIN status`.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::log::local_minute;
use crate::{clock, daemon, keychain, paths, queue};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastScrobble {
    pub artist: String,
    pub track: String,
    /// When the play started, UTC unix seconds.
    pub timestamp: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastError {
    pub message: String,
    /// UTC unix seconds.
    pub time: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    /// UTC unix seconds.
    pub daemon_started_at: u64,
    pub last_scrobble: Option<LastScrobble>,
    pub last_error: Option<LastError>,
    pub needs_auth: bool,
}

impl Status {
    /// `Ok(None)` if the daemon never ran.
    pub fn read(path: &Path) -> io::Result<Option<Status>> {
        match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(io::Error::other),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
}

/// The worker's copy of the status, saved whenever it changes.
#[derive(Debug)]
pub struct StatusFile {
    path: PathBuf,
    status: Status,
}

impl StatusFile {
    /// A fresh status for a daemon started at `started_at`: a restart means the
    /// credentials were just read again, so `needs_auth` starts false. The last scrobble
    /// and error of the previous run are kept.
    pub fn start(path: PathBuf, started_at: u64) -> (StatusFile, Option<io::Error>) {
        let previous = Status::read(&path).ok().flatten().unwrap_or_default();
        let mut file = StatusFile {
            path,
            status: previous,
        };
        let error = file
            .update(|s| {
                s.daemon_started_at = started_at;
                s.needs_auth = false;
            })
            .err();
        (file, error)
    }

    /// Applies `change` and saves if anything differs.
    pub fn update(&mut self, change: impl FnOnce(&mut Status)) -> io::Result<()> {
        let before = self.status.clone();
        change(&mut self.status);
        if self.status == before {
            return Ok(());
        }
        self.save()
    }

    #[cfg(test)]
    pub fn status(&self) -> &Status {
        &self.status
    }

    /// Atomic, like the queue (LFM-31).
    fn save(&self) -> io::Result<()> {
        let json = serde_json::to_vec_pretty(&self.status).map_err(io::Error::other)?;
        let tmp = self.path.with_extension("json.tmp");
        let _ = fs::remove_file(&tmp);
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(&json)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, &self.path)?;
        match self.path.parent() {
            Some(dir) => File::open(dir)?.sync_all(),
            None => Ok(()),
        }
    }
}

/// `BIN status` (SYS-51): reads files and the Keychain username; no network, and it
/// never creates or changes anything.
pub fn print() -> std::process::ExitCode {
    let data = paths::data_dir_path().ok();
    let (status, status_problem) = match data.as_ref().map(|d| Status::read(&d.join("status.json")))
    {
        Some(Ok(s)) => (s, None),
        Some(Err(e)) => (None, Some(e)),
        None => (None, None),
    };
    let installed = paths::agent_plist().is_ok_and(|p| p.exists());
    let running = daemon::running_elsewhere();
    println!(
        "daemon:        {}, agent {}",
        if running { "running" } else { "not running" },
        if installed {
            "installed"
        } else {
            "not installed (run `lastingfm install`)"
        }
    );

    let needs_auth = status.as_ref().is_some_and(|s| s.needs_auth);
    let auth = match keychain::username() {
        // `needs_auth` is cleared only when a daemon starts after `auth`.
        Ok(Some(_)) if needs_auth && running => "needs re-auth: run `lastingfm auth`".to_owned(),
        Ok(Some(name)) if needs_auth => {
            format!("{name}; the last run needed re-auth (run `lastingfm auth` if not done since)")
        }
        Ok(Some(name)) => format!("authenticated as {name}"),
        Ok(None) => "not authenticated (run `lastingfm auth`)".to_owned(),
        Err(e) => format!("unknown ({e})"),
    };
    println!("auth:          {auth}");

    let now = clock::wall_now() / 1000;
    let queue = data
        .map(|d| d.join("queue.json"))
        .map(|path| match fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<Vec<queue::Entry>>(&bytes) {
                Ok(entries) => match entries.iter().map(|e| e.timestamp).min() {
                    None => "empty".to_owned(),
                    Some(oldest) => format!(
                        "{} scrobble(s) waiting, oldest from {} ago",
                        entries.len(),
                        age(now.saturating_sub(oldest))
                    ),
                },
                Err(e) => format!("unreadable ({e})"),
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => "empty".to_owned(),
            Err(e) => format!("unreadable ({e})"),
        })
        .unwrap_or_else(|| "empty".to_owned());
    println!("queue:         {queue}");

    if let Some(e) = status_problem {
        println!("status file:   unreadable ({e})");
    }
    if let Some(s) = &status {
        if let Some(last) = &s.last_scrobble {
            println!(
                "last scrobble: {} - {} (played {})",
                last.artist,
                last.track,
                local_minute(last.timestamp)
            );
        }
        if let Some(err) = &s.last_error {
            println!(
                "last error:    {} ({})",
                err.message,
                local_minute(err.time)
            );
        }
    }
    std::process::ExitCode::SUCCESS
}

/// A rough age: `45 s`, `12 min`, `3 h`, `2 d`.
fn age(secs: u64) -> String {
    match secs {
        0..60 => format!("{secs} s"),
        60..3600 => format!("{} min", secs / 60),
        3600..86_400 => format!("{} h", secs / 3600),
        _ => format!("{} d", secs / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::queue::tests::temp_dir;

    #[test]
    fn start_keeps_history_and_clears_needs_auth() {
        let path = temp_dir("status").join("status.json");
        let (mut file, err) = StatusFile::start(path.clone(), 100);
        assert!(err.is_none());
        file.update(|s| {
            s.needs_auth = true;
            s.last_scrobble = Some(LastScrobble {
                artist: "a".into(),
                track: "t".into(),
                timestamp: 50,
            });
        })
        .unwrap();
        let (restarted, _) = StatusFile::start(path.clone(), 200);
        let s = Status::read(&path).unwrap().unwrap();
        assert_eq!(&s, restarted.status());
        assert_eq!(s.daemon_started_at, 200);
        assert!(!s.needs_auth);
        assert_eq!(s.last_scrobble.unwrap().timestamp, 50);
    }

    #[test]
    fn ages_are_rough() {
        assert_eq!(age(5), "5 s");
        assert_eq!(age(600), "10 min");
        assert_eq!(age(7200), "2 h");
        assert_eq!(age(3 * 86_400), "3 d");
    }

    #[test]
    fn unchanged_status_is_not_written() {
        let path = temp_dir("status-unchanged").join("status.json");
        let (mut file, _) = StatusFile::start(path.clone(), 100);
        fs::remove_file(&path).unwrap();
        file.update(|s| s.needs_auth = false).unwrap();
        assert!(!path.exists());
        file.update(|s| s.needs_auth = true).unwrap();
        assert!(path.exists());
    }
}
