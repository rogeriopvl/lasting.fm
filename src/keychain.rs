//! Credentials in the login Keychain, through `/usr/bin/security` (SYS-10..12, D-9).
//!
//! Writes go through `security -i` with the commands on stdin, so no secret ever appears
//! in a process's argv (SYS-12, Q-7). Reads use `find-generic-password -w`, which prints the
//! secret on a pipe. The item ACL trusts `/usr/bin/security`, which created it, so
//! rebuilding or upgrading `lastingfm` never causes a Keychain prompt.

use std::io::{self, Write};
use std::process::{Command, Stdio};

const SECURITY: &str = "/usr/bin/security";
const SERVICE: &str = "lasting.fm";
/// `security` exit status when the item does not exist.
const NOT_FOUND: i32 = 44;

#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
    pub api_key: String,
    pub api_secret: String,
    pub session_key: String,
    pub username: String,
}

// No `Debug` with values: credentials must never reach a log (SYS-10, SYS-57).
impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Credentials {{ username: {:?}, .. }}", self.username)
    }
}

impl Credentials {
    fn entries(&self) -> [(&'static str, &str); 4] {
        [
            ("api_key", &self.api_key),
            ("api_secret", &self.api_secret),
            ("session_key", &self.session_key),
            ("username", &self.username),
        ]
    }
}

/// `security -i` splits its input line on whitespace and quotes, so only values that
/// cannot break out of a quoted argument are accepted. Last.fm keys, secrets, session keys
/// and usernames all fit.
pub fn is_storable(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

/// Stores all four items, replacing existing ones, then reads them back to confirm.
pub fn store(creds: &Credentials) -> io::Result<()> {
    store_in(SERVICE, creds)
}

fn store_in(service: &str, creds: &Credentials) -> io::Result<()> {
    let mut script = String::new();
    for (account, value) in creds.entries() {
        if !is_storable(value) {
            return Err(io::Error::other(format!(
                "the {account} contains unexpected characters"
            )));
        }
        script.push_str(&format!(
            "add-generic-password -U -s \"{service}\" -a \"{account}\" -w \"{value}\"\n"
        ));
    }
    let mut child = Command::new(SECURITY)
        .arg("-i")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        // Its messages may echo the command line, secret included: never show them.
        .stderr(Stdio::null())
        .spawn()?;
    let mut stdin = child.stdin.take().expect("stdin is piped");
    stdin.write_all(script.as_bytes())?;
    drop(stdin);
    child.wait()?;
    match load_from(service)? {
        Some(stored) if stored == *creds => Ok(()),
        _ => Err(io::Error::other(
            "the Keychain did not keep the credentials",
        )),
    }
}

/// `Ok(None)` if any item is missing (not authenticated).
pub fn load() -> io::Result<Option<Credentials>> {
    load_from(SERVICE)
}

fn load_from(service: &str) -> io::Result<Option<Credentials>> {
    let (Some(api_key), Some(api_secret), Some(session_key), Some(username)) = (
        read(service, "api_key")?,
        read(service, "api_secret")?,
        read(service, "session_key")?,
        read(service, "username")?,
    ) else {
        return Ok(None);
    };
    Ok(Some(Credentials {
        api_key,
        api_secret,
        session_key,
        username,
    }))
}

/// The stored username only, without touching the secrets (for `BIN status`).
pub fn username() -> io::Result<Option<String>> {
    read(SERVICE, "username")
}

/// Removes every item; missing ones are fine (`BIN uninstall --purge`).
pub fn delete_all() -> io::Result<()> {
    for account in ["api_key", "api_secret", "session_key", "username"] {
        let status = Command::new(SECURITY)
            .args(["delete-generic-password", "-s", SERVICE, "-a", account])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        if !matches!(status.code(), Some(0) | Some(NOT_FOUND)) {
            return Err(io::Error::other(format!(
                "cannot delete the {account} ({status})"
            )));
        }
    }
    Ok(())
}

fn read(service: &str, account: &str) -> io::Result<Option<String>> {
    let output = Command::new(SECURITY)
        .args(["find-generic-password", "-s", service, "-a", account, "-w"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()?;
    match output.status.code() {
        Some(0) => {
            let value = String::from_utf8(output.stdout)
                .map_err(|_| io::Error::other(format!("the stored {account} is not UTF-8")))?;
            Ok(Some(value.trim_end_matches('\n').to_owned()))
        }
        Some(NOT_FOUND) => Ok(None),
        _ => Err(io::Error::other(format!(
            "cannot read the {account} from the Keychain ({})",
            output.status
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_quote_safe_values_are_storable() {
        assert!(is_storable("0123456789abcdef0123456789abcdef"));
        assert!(is_storable("some_user-name.1"));
        for bad in ["", "a b", "a\"b", "a\\b", "a\nb", "æ", &"x".repeat(257)] {
            assert!(!is_storable(bad), "{bad:?}");
        }
    }

    /// Writes to the real login Keychain under a throwaway service, then deletes it.
    #[test]
    #[ignore = "touches the login Keychain; run with --ignored"]
    fn keychain_round_trip() {
        let service = "lasting.fm.test";
        let creds = Credentials {
            api_key: "0123456789abcdef0123456789abcdef".into(),
            api_secret: "fedcba9876543210fedcba9876543210".into(),
            session_key: "sEsSiOn_KeY-1.0".into(),
            username: "test-user".into(),
        };
        store_in(service, &creds).unwrap();
        // -U replaces existing items.
        let updated = Credentials {
            username: "other".into(),
            ..creds.clone()
        };
        store_in(service, &updated).unwrap();
        assert_eq!(load_from(service).unwrap(), Some(updated));
        for (account, _) in creds.entries() {
            Command::new(SECURITY)
                .args(["delete-generic-password", "-s", service, "-a", account])
                .output()
                .unwrap();
        }
        assert_eq!(load_from(service).unwrap(), None);
    }

    #[test]
    fn debug_hides_secrets() {
        let c = Credentials {
            api_key: "KEY".into(),
            api_secret: "SECRET".into(),
            session_key: "SESSION".into(),
            username: "someone".into(),
        };
        let shown = format!("{c:?}");
        assert!(shown.contains("someone"));
        for secret in ["KEY", "SECRET", "SESSION"] {
            assert!(!shown.contains(secret));
        }
    }
}
