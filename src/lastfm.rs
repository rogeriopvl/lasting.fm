//! Last.fm web API: request signing and a minimal blocking client (spec/lastfm.md).
//!
//! Protocol details follow lastfm.md and are still tagged [assumed, Q-8] there.

use std::fmt;
use std::time::Duration;

use serde_json::Value;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

/// LFM-1
const API_ROOT: &str = "https://ws.audioscrobbler.com/2.0/";
/// LFM-3
const TIMEOUT: Duration = Duration::from_secs(15);
/// LFM-4: no personal data.
const USER_AGENT: &str = concat!("lasting.fm/", env!("CARGO_PKG_VERSION"));

#[derive(Debug)]
pub enum Error {
    /// The API answered with an error code (lastfm.md §5).
    Api { code: i64, message: String },
    /// No usable answer: network failure, timeout, or a non-JSON response.
    Transport(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Api { code, message } => write!(f, "Last.fm error {code}: {message}"),
            Error::Transport(why) => write!(f, "cannot reach Last.fm: {why}"),
        }
    }
}

/// LFM-5: lowercase hex md5 of the sorted `name` + `value` pairs, except `format`,
/// `callback` and `api_sig`, followed by the shared secret.
pub fn sign(params: &[(String, String)], secret: &str) -> String {
    format!("{:x}", md5::compute(signature_base(params, secret)))
}

fn signature_base(params: &[(String, String)], secret: &str) -> String {
    let mut signed: Vec<&(String, String)> = params
        .iter()
        .filter(|(name, _)| !matches!(name.as_str(), "format" | "callback" | "api_sig"))
        .collect();
    // Plain byte order, so `artist[10]` sorts before `artist[2]` (LFM-6).
    signed.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    let mut base = String::new();
    for (name, value) in signed {
        base.push_str(name);
        base.push_str(value);
    }
    base.push_str(secret);
    base
}

pub struct Client {
    agent: ureq::Agent,
    api_key: String,
    secret: String,
    session_key: Option<String>,
}

impl Client {
    pub fn new(api_key: &str, secret: &str, session_key: Option<&str>) -> Self {
        let agent = ureq::Agent::config_builder()
            .tls_config(
                TlsConfig::builder()
                    .provider(TlsProvider::NativeTls)
                    .root_certs(RootCerts::PlatformVerifier)
                    .build(),
            )
            .timeout_global(Some(TIMEOUT))
            // API errors come with 4xx statuses and a JSON body we want to read.
            .http_status_as_error(false)
            .user_agent(USER_AGENT)
            .build()
            .new_agent();
        Client {
            agent,
            api_key: api_key.to_owned(),
            secret: secret.to_owned(),
            session_key: session_key.map(str::to_owned),
        }
    }

    /// Calls a signed method with a POST form body (LFM-2) and returns the JSON answer.
    pub fn call(&self, method: &str, params: &[(&str, &str)]) -> Result<Value, Error> {
        let mut form: Vec<(String, String)> = vec![
            ("method".into(), method.into()),
            ("api_key".into(), self.api_key.clone()),
        ];
        if let Some(sk) = &self.session_key {
            form.push(("sk".into(), sk.clone()));
        }
        form.extend(params.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        let sig = sign(&form, &self.secret);
        form.push(("api_sig".into(), sig));
        form.push(("format".into(), "json".into()));

        let mut response = self
            .agent
            .post(API_ROOT)
            .send_form(form.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .map_err(|e| Error::Transport(e.to_string()))?;
        let status = response.status();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(|e| Error::Transport(e.to_string()))?;
        parse_response(status.as_u16(), &body)
    }
}

fn parse_response(status: u16, body: &str) -> Result<Value, Error> {
    let Ok(json) = serde_json::from_str::<Value>(body) else {
        return Err(Error::Transport(format!(
            "HTTP {status} without a JSON body"
        )));
    };
    if let Some(code) = json.get("error").and_then(Value::as_i64) {
        let message = json
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("no message")
            .to_owned();
        return Err(Error::Api { code, message });
    }
    if !(200..300).contains(&status) {
        return Err(Error::Transport(format!("HTTP {status}")));
    }
    Ok(json)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn signature_sorts_bytewise_and_skips_unsigned_params() {
        let p = params(&[
            ("method", "track.scrobble"),
            ("format", "json"),
            ("artist[2]", "y"),
            ("callback", "cb"),
            ("artist[10]", "x"),
            ("api_key", "k"),
            ("artist[0]", "æ"),
            ("artist[1]", "z"),
        ]);
        assert_eq!(
            signature_base(&p, "s"),
            // ASCII order: `artist[10]` before `artist[1]` and `artist[2]` (LFM-6).
            "api_keykartist[0]æartist[10]xartist[1]zartist[2]ymethodtrack.scrobbles"
        );
        // Expected value from `md5 -s` on the string above (UTF-8).
        assert_eq!(sign(&p, "s"), "f0c013e68b63efc723884f915620a6a7");
    }

    #[test]
    fn signature_of_a_simple_call() {
        let p = params(&[("method", "auth.getToken"), ("api_key", "xxxx")]);
        assert_eq!(sign(&p, "secret"), "886c60f9b26c75e27466a022384370dd");
    }

    /// Calls the real API with a dummy key: checks TLS, the form POST and error parsing.
    #[test]
    #[ignore = "needs the network; run with --ignored"]
    fn real_api_rejects_a_dummy_key() {
        let client = Client::new(&"0".repeat(32), "secret", None);
        match client.call("auth.getToken", &[]) {
            Err(Error::Api { code, message }) => println!("API error {code}: {message}"),
            other => panic!("expected an API error, got {other:?}"),
        }
    }

    #[test]
    fn api_errors_are_parsed() {
        let err = parse_response(403, r#"{"error":14,"message":"Unauthorized Token"}"#);
        assert!(matches!(err, Err(Error::Api { code: 14, .. })));
        assert!(matches!(
            parse_response(502, "<html>"),
            Err(Error::Transport(_))
        ));
        assert!(matches!(
            parse_response(500, "{}"),
            Err(Error::Transport(_))
        ));
        assert!(parse_response(200, r#"{"token":"t"}"#).is_ok());
    }
}
