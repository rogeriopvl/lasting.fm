//! `BIN auth`: the interactive Last.fm desktop login (LFM-10..12), then SYS-13.

use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};

use serde_json::Value;

use crate::keychain::{self, Credentials};
use crate::lastfm::{Client, Error};

/// auth.getSession errors (LFM-10): not approved yet, expired, invalid.
const TOKEN_NOT_AUTHORIZED: i64 = 14;
const TOKEN_EXPIRED: i64 = 15;
const TOKEN_INVALID: i64 = 4;
const AGENT_LABEL: &str = "fm.lasting.agent";

pub fn run() -> ExitCode {
    match login() {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("lastingfm: {msg}");
            ExitCode::from(1)
        }
    }
}

/// LFM-11: any failure returns before the Keychain is touched.
fn login() -> Result<(), String> {
    // SAFETY: `isatty` only inspects the descriptor.
    if unsafe { libc::isatty(libc::STDIN_FILENO) } != 1 {
        return Err("auth must be run in a terminal".into());
    }
    println!("Create an API account at https://www.last.fm/api/account/create if you have none.");
    let api_key = prompt("API key: ")?;
    let api_secret = prompt_hidden("Shared secret (hidden): ")?;
    for (what, value) in [("API key", &api_key), ("shared secret", &api_secret)] {
        if !keychain::is_storable(value) {
            return Err(format!("that {what} does not look right"));
        }
    }

    let client = Client::new(&api_key, &api_secret, None);
    let token = client
        .call("auth.getToken", &[])
        .map_err(|e| explain(&e))?
        .get("token")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or("Last.fm sent no token")?;

    let url = format!("https://www.last.fm/api/auth/?api_key={api_key}&token={token}");
    println!("\nApprove access in your browser. If it does not open, visit:\n  {url}\n");
    let _ = Command::new("/usr/bin/open")
        .arg(&url)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    let session = loop {
        prompt("Press Enter once you have approved access... ")?;
        match client.call("auth.getSession", &[("token", &token)]) {
            Ok(answer) => break answer,
            Err(Error::Api {
                code: TOKEN_NOT_AUTHORIZED,
                ..
            }) => println!("Not approved yet: approve in the browser, then press Enter again."),
            Err(Error::Api {
                code: TOKEN_EXPIRED | TOKEN_INVALID,
                ..
            }) => {
                return Err(
                    "the approval link is no longer valid (links last 60 minutes); \
                     run `lastingfm auth` again"
                        .into(),
                );
            }
            Err(e) => return Err(explain(&e)),
        }
    };
    let field = |name: &str| {
        session
            .pointer(&format!("/session/{name}"))
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| format!("Last.fm sent no session {name}"))
    };
    let creds = Credentials {
        api_key,
        api_secret,
        session_key: field("key")?,
        username: field("name")?,
    };
    keychain::store(&creds).map_err(|e| format!("cannot save to the Keychain: {e}"))?;
    println!("Authenticated as {}", creds.username);
    restart_agent();
    Ok(())
}

fn explain(e: &Error) -> String {
    match e {
        Error::Api { code: 10 | 26, .. } => format!("{e} (check the API key)"),
        Error::Api { code: 4 | 13, .. } => format!("{e} (check the shared secret)"),
        _ => e.to_string(),
    }
}

/// SYS-13: the daemon reads credentials at start, so restart it if it is installed.
fn restart_agent() {
    let plist = std::env::var_os("HOME")
        .map(|home| PathBuf::from(home).join(format!("Library/LaunchAgents/{AGENT_LABEL}.plist")));
    if !plist.is_some_and(|p| p.exists()) {
        println!("The background agent is not installed yet; run `lastingfm install`.");
        return;
    }
    // SAFETY: `getuid` cannot fail.
    let target = format!("gui/{}/{AGENT_LABEL}", unsafe { libc::getuid() });
    match Command::new("/bin/launchctl")
        .args(["kickstart", "-k", &target])
        .status()
    {
        Ok(s) if s.success() => println!("Restarted the background agent."),
        _ => println!("Could not restart the background agent; run `lastingfm install`."),
    }
}

fn prompt(text: &str) -> Result<String, String> {
    print!("{text}");
    io::stdout().flush().map_err(|e| e.to_string())?;
    read_line()
}

/// Reads a line with terminal echo turned off.
fn prompt_hidden(text: &str) -> Result<String, String> {
    print!("{text}");
    io::stdout().flush().map_err(|e| e.to_string())?;
    let fd = libc::STDIN_FILENO;
    // SAFETY: `termios` is plain data filled in by `tcgetattr` on our own stdin.
    let original = unsafe {
        let mut t: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(fd, &mut t) != 0 {
            return Err("cannot read terminal settings".into());
        }
        t
    };
    let mut silent = original;
    silent.c_lflag &= !libc::ECHO;
    // SAFETY: only changes the echo flag of our own terminal; restored below.
    unsafe { libc::tcsetattr(fd, libc::TCSANOW, &silent) };
    let line = read_line();
    // SAFETY: restores the settings read above.
    unsafe { libc::tcsetattr(fd, libc::TCSANOW, &original) };
    println!();
    line
}

fn read_line() -> Result<String, String> {
    let mut line = String::new();
    match io::stdin().lock().read_line(&mut line) {
        Ok(0) => Err("input closed".into()),
        Ok(_) => Ok(line.trim().to_owned()),
        Err(e) => Err(e.to_string()),
    }
}
