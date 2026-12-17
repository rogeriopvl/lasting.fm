//! The persistent scrobble queue (LFM-30, LFM-31, LFM-38).

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::scrobble::Track;

/// One scrobble waiting to be sent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub artist: String,
    pub track: String,
    pub album: String,
    pub duration_secs: u64,
    /// When the play started, UTC unix seconds (SCR-20).
    pub timestamp: u64,
}

impl Entry {
    pub fn new(track: &Track, timestamp: u64) -> Self {
        Entry {
            artist: track.artist.clone(),
            track: track.name.clone(),
            album: track.album.clone(),
            duration_secs: track.duration_ms / 1000,
            timestamp,
        }
    }
}

/// Entries oldest first, mirrored to a JSON file on every change.
#[derive(Debug)]
pub struct Queue {
    path: PathBuf,
    entries: Vec<Entry>,
    /// False when the file on disk could not be read or moved aside: it is then never
    /// written over, and the queue lives in memory only (LFM-38).
    writable: bool,
}

impl Queue {
    /// Loads the queue file. A missing file is an empty queue. A file that cannot be read
    /// as a queue is moved aside, never deleted (LFM-38); the message says where.
    pub fn load(path: PathBuf) -> (Queue, Option<String>) {
        let entries = match fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice(&bytes) {
                Ok(entries) => entries,
                Err(e) => {
                    let aside = path.with_extension(format!("json.corrupt-{}", unix_now()));
                    let (writable, note) = match fs::rename(&path, &aside) {
                        Ok(()) => (
                            true,
                            format!(
                                "queue file is unreadable ({e}); moved it to {}",
                                aside.display()
                            ),
                        ),
                        Err(re) => (
                            false,
                            format!(
                                "queue file is unreadable ({e}) and could not be moved aside \
                                 ({re}); new scrobbles are kept in memory only"
                            ),
                        ),
                    };
                    return (
                        Queue {
                            path,
                            entries: Vec::new(),
                            writable,
                        },
                        Some(note),
                    );
                }
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(e) => {
                return (
                    Queue {
                        path,
                        entries: Vec::new(),
                        writable: false,
                    },
                    Some(format!(
                        "cannot read the queue file ({e}); it is left untouched and new \
                         scrobbles are kept in memory only"
                    )),
                );
            }
        };
        (
            Queue {
                path,
                entries,
                writable: true,
            },
            None,
        )
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn push(&mut self, entry: Entry) -> io::Result<()> {
        self.entries.push(entry);
        self.save()
    }

    /// Removes the first `n` entries.
    pub fn remove_front(&mut self, n: usize) -> io::Result<()> {
        self.entries.drain(..n.min(self.entries.len()));
        self.save()
    }

    /// Removes the entry at `index`.
    pub fn remove(&mut self, index: usize) -> io::Result<()> {
        self.entries.remove(index);
        self.save()
    }

    /// LFM-31: write a temp file in the same directory, fsync it, rename it over the queue.
    fn save(&self) -> io::Result<()> {
        if !self.writable {
            return Err(io::Error::other(
                "the queue file could not be read, so it is not overwritten",
            ));
        }
        let json = serde_json::to_vec_pretty(&self.entries).map_err(io::Error::other)?;
        let tmp = self.path.with_extension("json.tmp");
        // A temp file left by a crash would keep its old mode.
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
        sync_dir(&self.path)
    }
}

/// Makes the rename itself durable.
fn sync_dir(path: &Path) -> io::Result<()> {
    match path.parent() {
        Some(dir) => File::open(dir)?.sync_all(),
        None => Ok(()),
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A fresh, empty directory for one test.
    pub fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "lastingfm-test-{}-{name}-{}",
            std::process::id(),
            unix_now()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    pub fn entry(n: u64) -> Entry {
        Entry {
            artist: format!("Artist {n}"),
            track: format!("Track {n}"),
            album: "Album æ".into(),
            duration_secs: 200,
            timestamp: 1_797_000_000 + n,
        }
    }

    #[test]
    fn missing_file_is_an_empty_queue() {
        let dir = temp_dir("missing");
        let (q, note) = Queue::load(dir.join("queue.json"));
        assert!(q.is_empty());
        assert!(note.is_none());
    }

    #[test]
    fn changes_are_persisted_and_reloaded() {
        let dir = temp_dir("persist");
        let path = dir.join("queue.json");
        let (mut q, _) = Queue::load(path.clone());
        q.push(entry(1)).unwrap();
        q.push(entry(2)).unwrap();
        q.push(entry(3)).unwrap();
        q.remove_front(1).unwrap();
        q.remove(1).unwrap();
        let (reloaded, note) = Queue::load(path);
        assert!(note.is_none());
        assert_eq!(reloaded.entries(), &[entry(2)]);
        // No temp file is left behind.
        assert!(!dir.join("queue.json.tmp").exists());
    }

    #[test]
    fn unreadable_file_is_never_overwritten() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("unreadable");
        let path = dir.join("queue.json");
        let (mut q, _) = Queue::load(path.clone());
        q.push(entry(1)).unwrap();
        let original = fs::read(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        let (mut q, note) = Queue::load(path.clone());
        assert!(note.unwrap().contains("memory only"));
        assert!(q.push(entry(9)).is_err());
        assert_eq!(q.entries(), &[entry(9)], "kept in memory");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(fs::read(&path).unwrap(), original);
    }

    #[test]
    fn corrupt_file_is_moved_aside() {
        let dir = temp_dir("corrupt");
        let path = dir.join("queue.json");
        fs::write(&path, b"[{not json").unwrap();
        let (q, note) = Queue::load(path.clone());
        assert!(q.is_empty());
        assert!(note.unwrap().contains("moved it to"));
        assert!(!path.exists());
        let kept: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n.starts_with("queue.json.corrupt-"))
            .collect();
        assert_eq!(kept.len(), 1);
    }
}
