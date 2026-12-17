//! `BIN run`: single-instance lock, signals and the two threads (SYS-40..47).

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::ExitCode;
use std::sync::mpsc;

use objc2::MainThreadMarker;

use crate::{error, info, listener, paths, worker};

pub fn run(mtm: MainThreadMarker, dump_events: bool) -> ExitCode {
    // Kept open for the life of the process; the lock goes with it.
    let data_dir = match paths::data_dir() {
        Ok(dir) => dir,
        Err(e) => {
            error!("cannot create the data directory: {e}");
            return ExitCode::from(1);
        }
    };
    exit_on_sigterm();
    let lock_path = data_dir.join("daemon.lock");
    let _lock = match lock(&lock_path) {
        Ok(Some(file)) => file,
        Ok(None) if started_by_agent() => {
            // SYS-42: waiting, rather than exiting, spares launchd's KeepAlive restart
            // every 10 s for as long as a `run` in a terminal is up.
            info!("another lastingfm is running; waiting for it to stop");
            match wait_for_lock(&lock_path) {
                Ok(file) => file,
                Err(e) => {
                    error!("cannot take the daemon lock: {e}");
                    return ExitCode::from(1);
                }
            }
        }
        Ok(None) => {
            eprintln!("lastingfm: already running");
            return ExitCode::from(1);
        }
        Err(e) => {
            error!("cannot take the daemon lock: {e}");
            return ExitCode::from(1);
        }
    };

    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("worker".into())
        .spawn(move || {
            worker::run(rx, &data_dir);
            // The listener holds the sender forever, so this is unreachable in practice.
            error!("worker stopped");
            std::process::exit(1);
        });
    if let Err(e) = spawned {
        error!("cannot start the worker thread: {e}");
        return ExitCode::from(1);
    }
    info!(
        "lastingfm {} started (pid {})",
        env!("CARGO_PKG_VERSION"),
        std::process::id()
    );
    listener::run(mtm, tx, dump_events)
}

/// launchd sets `XPC_SERVICE_NAME` to the job's label.
fn started_by_agent() -> bool {
    std::env::var_os("XPC_SERVICE_NAME").is_some_and(|name| name == paths::AGENT_LABEL)
}

/// True if another process holds the daemon lock (SYS-42). Creates nothing.
pub fn running_elsewhere() -> bool {
    paths::data_dir_path().is_ok_and(|dir| lock_held(&dir.join("daemon.lock")))
}

/// Probes with a shared lock: it conflicts with the daemon's exclusive one, but never
/// keeps a starting daemon from taking it.
fn lock_held(path: &Path) -> bool {
    let Ok(file) = File::open(path) else {
        return false;
    };
    // SAFETY: `flock` on a descriptor we own; closing it releases a lock we got.
    let held = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) } != 0;
    held && io::Error::last_os_error().raw_os_error() == Some(libc::EWOULDBLOCK)
}

/// Blocks until the other instance releases the lock.
fn wait_for_lock(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)?;
    loop {
        // SAFETY: as in `lock`; a signal interrupting the wait is retried.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0 {
            return Ok(file);
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

/// SYS-42: takes an exclusive `flock`; `Ok(None)` if another instance holds it.
fn lock(path: &Path) -> io::Result<Option<File>> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)?;
    // SAFETY: `flock` on a file descriptor we own; no memory is shared.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(Some(file));
    }
    let err = io::Error::last_os_error();
    if err.raw_os_error() == Some(libc::EWOULDBLOCK) {
        Ok(None)
    } else {
        Err(err)
    }
}

/// SYS-46: exit promptly with code 0. The queue is always durable (LFM-30) and the play in
/// progress is dropped (D-12), so there is nothing to flush.
fn exit_on_sigterm() {
    extern "C" fn on_sigterm(_: libc::c_int) {
        // SAFETY: `_exit` is async-signal-safe.
        unsafe { libc::_exit(0) }
    }
    // SAFETY: installs a handler that only calls an async-signal-safe function.
    unsafe {
        libc::signal(
            libc::SIGTERM,
            on_sigterm as extern "C" fn(libc::c_int) as libc::sighandler_t,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::queue::tests::temp_dir;

    #[test]
    fn lock_probe_sees_a_held_lock_and_leaves_a_free_one() {
        let path = temp_dir("lock").join("daemon.lock");
        assert!(!lock_held(&path), "no file");
        let held = lock(&path).unwrap().expect("free");
        assert!(lock_held(&path));
        drop(held);
        assert!(!lock_held(&path));
        assert!(lock(&path).unwrap().is_some(), "probe left it free");
    }

    #[test]
    fn waiting_for_the_lock_returns_once_it_is_released() {
        let path = temp_dir("lock-wait").join("daemon.lock");
        let held = lock(&path).unwrap().expect("free");
        let waiter = {
            let path = path.clone();
            std::thread::spawn(move || wait_for_lock(&path).map(|_| ()))
        };
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!waiter.is_finished(), "waits while held");
        drop(held);
        waiter.join().unwrap().unwrap();
    }
}
