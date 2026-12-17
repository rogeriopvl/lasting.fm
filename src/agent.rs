//! `BIN install` / `BIN uninstall [--purge]`: the user LaunchAgent (SYS-30..32).

use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Output, Stdio};
use std::time::Duration;

use crate::{daemon, keychain, paths, queue};

const LAUNCHCTL: &str = "/bin/launchctl";

pub fn install() -> ExitCode {
    report(try_install())
}

pub fn uninstall(purge: bool) -> ExitCode {
    report(try_uninstall(purge))
}

fn report(result: Result<(), String>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("lastingfm: {msg}");
            ExitCode::from(1)
        }
    }
}

fn try_install() -> Result<(), String> {
    let exe = stable_executable()?;
    let log = paths::log_file().map_err(|e| e.to_string())?;
    let plist = paths::agent_plist().map_err(|e| e.to_string())?;
    for dir in [log.parent(), plist.parent()].into_iter().flatten() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    // Checked before loading the agent, which would itself hold the lock. With an agent
    // already installed, the running daemon is most likely that agent.
    let foreground = daemon::running_elsewhere() && !agent_loaded();
    write_atomically(&plist, plist_xml(&exe, &log).as_bytes())
        .map_err(|e| format!("cannot write {}: {e}", plist.display()))?;

    // Idempotent: unload a previous version first (fails harmlessly if not loaded).
    let _ = launchctl(&["bootout", &paths::agent_target()]);
    bootstrap(&plist)?;

    println!("Installed: lasting.fm runs in the background and at every login.");
    println!("  program: {}", exe.display());
    println!("  log:     {}", log.display());
    if foreground {
        println!(
            "Note: another lastingfm is running (probably `lastingfm run` in a terminal); \
             the agent takes over once it stops."
        );
    }
    if !matches!(keychain::username(), Ok(Some(_))) {
        println!("Not authenticated yet: run `lastingfm auth`.");
    }
    Ok(())
}

/// `bootout` can return before the old instance is fully gone; `bootstrap` then fails
/// with an I/O error for a moment.
fn bootstrap(plist: &Path) -> Result<(), String> {
    let plist = plist.to_string_lossy();
    let mut last = String::new();
    for _ in 0..10 {
        match launchctl(&["bootstrap", &paths::gui_domain(), &plist]) {
            Ok(out) if out.status.success() => return Ok(()),
            Ok(out) => last = String::from_utf8_lossy(&out.stderr).trim().to_owned(),
            Err(e) => return Err(format!("cannot run launchctl: {e}")),
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    Err(format!("launchctl could not load the agent: {last}"))
}

fn try_uninstall(purge: bool) -> Result<(), String> {
    if purge && daemon::running_elsewhere() && !agent_loaded() {
        return Err(still_running());
    }
    if purge && !confirm_purge()? {
        println!("Nothing changed.");
        return Ok(());
    }
    let plist = paths::agent_plist().map_err(|e| e.to_string())?;
    // SYS-32: ignore "not loaded".
    let _ = launchctl(&["bootout", &paths::agent_target()]);
    if purge && daemon::running_elsewhere() {
        // Its queue and lock would be deleted under it, and a later agent would run next
        // to it (SYS-42).
        return Err(still_running());
    }
    match fs::remove_file(&plist) {
        Ok(()) => println!("Removed the background agent."),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            println!("The background agent was not installed.")
        }
        Err(e) => return Err(format!("cannot remove {}: {e}", plist.display())),
    }
    if purge {
        keychain::delete_all().map_err(|e| format!("cannot clear the Keychain: {e}"))?;
        for dir in [paths::data_dir_path(), paths::log_dir()] {
            let dir = dir.map_err(|e| e.to_string())?;
            match fs::remove_dir_all(&dir) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("cannot remove {}: {e}", dir.display())),
            }
        }
        println!("Removed the credentials, the queue, the status and the logs.");
    }
    Ok(())
}

/// SYS-21: the one interactive confirmation; defaults to no.
fn confirm_purge() -> Result<bool, String> {
    // SAFETY: `isatty` only inspects the descriptor.
    if unsafe { libc::isatty(libc::STDIN_FILENO) } != 1 {
        return Err("--purge asks for confirmation, so it must be run in a terminal".into());
    }
    println!("This removes the background agent, your Last.fm credentials from the Keychain,");
    println!("the scrobble queue, the status file and the logs.");
    if let Some(warning) = paths::data_dir_path().ok().and_then(|d| queue_warning(&d)) {
        println!("{warning}");
    }
    print!("Continue? [y/N] ");
    io::stdout().flush().map_err(|e| e.to_string())?;
    let mut answer = String::new();
    io::stdin()
        .lock()
        .read_line(&mut answer)
        .map_err(|e| e.to_string())?;
    Ok(matches!(answer.trim(), "y" | "Y" | "yes" | "Yes"))
}

/// What purging would lose from the queue, if anything.
fn queue_warning(data_dir: &Path) -> Option<String> {
    let mut found = Vec::new();
    for entry in fs::read_dir(data_dir).ok()?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == "queue.json" {
            match fs::read(entry.path())
                .ok()
                .and_then(|b| serde_json::from_slice::<Vec<queue::Entry>>(&b).ok())
            {
                Some(q) if q.is_empty() => {}
                Some(q) => found.push(format!(
                    "{} scrobble(s) not yet sent to Last.fm will be lost.",
                    q.len()
                )),
                None => found.push("An unreadable queue file will be deleted.".into()),
            }
        } else if name.starts_with("queue.json.corrupt-") {
            found.push(format!("{name} (set aside as unreadable) will be deleted."));
        }
    }
    (!found.is_empty()).then(|| found.join("\n"))
}

fn still_running() -> String {
    "lastingfm is still running (probably `lastingfm run` in a terminal); stop it and run \
     `lastingfm uninstall --purge` again"
        .into()
}

fn agent_loaded() -> bool {
    launchctl(&["print", &paths::agent_target()]).is_ok_and(|out| out.status.success())
}

/// SYS-31: never point launchd into a versioned Homebrew `Cellar` path, which disappears
/// on the next `brew upgrade`; use the stable link in `<prefix>/bin` instead.
fn stable_executable() -> Result<PathBuf, String> {
    let exe = std::env::current_exe()
        .and_then(|p| p.canonicalize())
        .map_err(|e| format!("cannot locate this program: {e}"))?;
    stable_path(&exe)
}

fn stable_path(exe: &Path) -> Result<PathBuf, String> {
    let text = exe.to_string_lossy();
    let Some(at) = text.find("/Cellar/") else {
        return Ok(exe.to_path_buf());
    };
    let linked = PathBuf::from(&text[..at]).join("bin/lastingfm");
    if linked.exists() {
        Ok(linked)
    } else {
        Err(format!(
            "{} is inside Homebrew's Cellar and {} does not exist; run `brew link lastingfm`",
            exe.display(),
            linked.display()
        ))
    }
}

/// SYS-30
fn plist_xml(exe: &Path, log: &Path) -> String {
    let exe = xml_escape(&exe.to_string_lossy());
    let log = xml_escape(&log.to_string_lossy());
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{label}</string>
    <key>ProgramArguments</key>
    <array>
        <string>{exe}</string>
        <string>run</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <true/>
    <key>ProcessType</key>
    <string>Background</string>
    <key>StandardOutPath</key>
    <string>{log}</string>
    <key>StandardErrorPath</key>
    <string>{log}</string>
</dict>
</plist>
"#,
        label = paths::AGENT_LABEL
    )
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn launchctl(args: &[&str]) -> io::Result<Output> {
    Command::new(LAUNCHCTL)
        .args(args)
        .stdin(Stdio::null())
        .output()
}

fn write_atomically(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension("plist.tmp");
    let _ = fs::remove_file(&tmp);
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o644)
        .open(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::queue::tests::temp_dir;

    #[test]
    fn cellar_paths_use_the_stable_link() {
        let prefix = temp_dir("brew");
        let cellar = prefix.join("Cellar/lastingfm/0.1.0/bin/lastingfm");
        assert!(stable_path(&cellar).is_err(), "no link yet");
        fs::create_dir_all(prefix.join("bin")).unwrap();
        fs::write(prefix.join("bin/lastingfm"), b"").unwrap();
        assert_eq!(stable_path(&cellar).unwrap(), prefix.join("bin/lastingfm"));
    }

    #[test]
    fn purge_warning_names_what_would_be_lost() {
        let dir = temp_dir("purge-warning");
        assert_eq!(queue_warning(&dir), None);
        fs::write(dir.join("queue.json"), b"[]").unwrap();
        assert_eq!(queue_warning(&dir), None);
        let q = serde_json::to_vec(&[crate::queue::tests::entry(1)]).unwrap();
        fs::write(dir.join("queue.json"), q).unwrap();
        assert!(queue_warning(&dir).unwrap().starts_with("1 scrobble(s)"));
        fs::write(dir.join("queue.json"), b"{").unwrap();
        assert!(queue_warning(&dir).unwrap().contains("unreadable queue"));
        fs::write(dir.join("queue.json.corrupt-1"), b"x").unwrap();
        assert!(
            queue_warning(&dir)
                .unwrap()
                .contains("queue.json.corrupt-1")
        );
    }

    #[test]
    fn plist_replace_leaves_no_temp_file() {
        let dir = temp_dir("plist-write");
        let path = dir.join("a.plist");
        write_atomically(&path, b"one").unwrap();
        write_atomically(&path, b"two").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"two");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    }

    #[test]
    fn other_paths_are_kept() {
        let p = Path::new("/Users/x/src/lasting.fm/target/release/lastingfm");
        assert_eq!(stable_path(p).unwrap(), p);
    }

    #[test]
    fn plist_has_the_required_keys_and_escapes_paths() {
        let xml = plist_xml(Path::new("/a&b/lastingfm"), Path::new("/logs/l.log"));
        for needle in [
            "<string>fm.lasting.agent</string>",
            "<string>/a&amp;b/lastingfm</string>",
            "<string>run</string>",
            "<key>RunAtLoad</key>\n    <true/>",
            "<key>KeepAlive</key>\n    <true/>",
            "<string>Background</string>",
            "<key>StandardErrorPath</key>\n    <string>/logs/l.log</string>",
        ] {
            assert!(xml.contains(needle), "missing {needle}");
        }
    }

    /// Checks the generated plist with Apple's own validator.
    #[test]
    fn plist_passes_plutil() {
        let path = temp_dir("plutil").join("agent.plist");
        fs::write(
            &path,
            plist_xml(Path::new("/x/lastingfm"), Path::new("/l.log")),
        )
        .unwrap();
        let ok = Command::new("/usr/bin/plutil")
            .arg("-lint")
            .arg(&path)
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok);
    }
}
