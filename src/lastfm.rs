//! Last.fm web API: request signing and a minimal blocking client (spec/lastfm.md).
//!
//! Protocol details follow lastfm.md, which was checked against the official docs (Q-8).

use std::fmt;
use std::time::Duration;

use serde_json::Value;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

use crate::queue::Entry;
use crate::scrobble::Track;

/// LFM-1
const API_ROOT: &str = "https://ws.audioscrobbler.com/2.0/";
/// LFM-3
const TIMEOUT: Duration = Duration::from_secs(15);
/// LFM-4: no personal data.
const USER_AGENT: &str = concat!("lasting.fm/", env!("CARGO_PKG_VERSION"));

/// What Last.fm did with one scrobble of a successful batch (LFM-33).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Accepted,
    Ignored { code: i64, message: String },
}

/// LFM-32: at most this many scrobbles per `track.scrobble` call.
pub const MAX_BATCH: usize = 50;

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

impl Client {
    /// LFM-20
    pub fn update_now_playing(&self, track: &Track) -> Result<(), Error> {
        let duration = (track.duration_ms / 1000).to_string();
        self.call(
            "track.updateNowPlaying",
            &[
                ("artist", &track.artist),
                ("track", &track.name),
                ("album", &track.album),
                ("duration", &duration),
            ],
        )
        .map(|_| ())
    }

    /// LFM-32: one batch, indexed parameters; one outcome per entry, in order.
    pub fn scrobble(&self, batch: &[Entry]) -> Result<Vec<Outcome>, Error> {
        assert!(!batch.is_empty() && batch.len() <= MAX_BATCH);
        let owned = scrobble_params(batch);
        let params: Vec<(&str, &str)> = owned
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let answer = self.call("track.scrobble", &params)?;
        // Only an answer that reports scrobbles proves Last.fm processed the batch; anything
        // else is retried rather than counted as sent.
        if answer.get("scrobbles").is_none() {
            return Err(Error::Transport(format!(
                "track.scrobble answer without scrobbles: {answer}"
            )));
        }
        Ok(parse_scrobble_outcomes(&answer, batch.len()))
    }
}

fn scrobble_params(batch: &[Entry]) -> Vec<(String, String)> {
    let mut params = Vec::with_capacity(batch.len() * 5);
    for (i, e) in batch.iter().enumerate() {
        params.push((format!("artist[{i}]"), e.artist.clone()));
        params.push((format!("track[{i}]"), e.track.clone()));
        params.push((format!("album[{i}]"), e.album.clone()));
        params.push((format!("duration[{i}]"), e.duration_secs.to_string()));
        params.push((format!("timestamp[{i}]"), e.timestamp.to_string()));
    }
    params
}

/// The JSON layout is not documented (the docs show XML), so this is lenient: `scrobble`
/// may be one object or a list, and `code` a string or a number. If the per-entry details
/// cannot be matched to the batch, every entry counts as accepted: the call succeeded, and
/// keeping the entries would only resend them.
fn parse_scrobble_outcomes(answer: &Value, expected: usize) -> Vec<Outcome> {
    let items: Vec<&Value> = match answer.pointer("/scrobbles/scrobble") {
        Some(Value::Array(list)) => list.iter().collect(),
        Some(single @ Value::Object(_)) => vec![single],
        _ => Vec::new(),
    };
    if items.len() != expected {
        crate::warn!(
            "unexpected track.scrobble response ({} results for {expected} scrobbles): {answer}",
            items.len()
        );
        return vec![Outcome::Accepted; expected];
    }
    items
        .into_iter()
        .map(|item| {
            let ignored = item.get("ignoredMessage");
            let code = ignored
                .and_then(|m| m.get("code"))
                .and_then(|c| c.as_i64().or_else(|| c.as_str()?.trim().parse().ok()))
                .unwrap_or(0);
            if code == 0 {
                Outcome::Accepted
            } else {
                let message = ignored
                    .and_then(|m| m.get("#text"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_owned();
                Outcome::Ignored { code, message }
            }
        })
        .collect()
}

fn parse_response(status: u16, body: &str) -> Result<Value, Error> {
    let Ok(json) = serde_json::from_str::<Value>(body) else {
        return Err(Error::Transport(format!(
            "HTTP {status} without a JSON body"
        )));
    };
    let code = json
        .get("error")
        .and_then(|c| c.as_i64().or_else(|| c.as_str()?.trim().parse().ok()));
    if let Some(code) = code {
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
    fn scrobble_outcomes_accept_list_or_single_object() {
        let list: Value = serde_json::from_str(
            r##"{"scrobbles":{"scrobble":[
                {"ignoredMessage":{"code":"0","#text":""}},
                {"ignoredMessage":{"code":"1","#text":"Artist name failed filter"}}
            ],"@attr":{"accepted":1,"ignored":1}}}"##,
        )
        .unwrap();
        assert_eq!(
            parse_scrobble_outcomes(&list, 2),
            vec![
                Outcome::Accepted,
                Outcome::Ignored {
                    code: 1,
                    message: "Artist name failed filter".into()
                }
            ]
        );
        let single: Value = serde_json::from_str(
            r##"{"scrobbles":{"scrobble":{"ignoredMessage":{"code":3,"#text":"too old"}}}}"##,
        )
        .unwrap();
        assert_eq!(
            parse_scrobble_outcomes(&single, 1),
            vec![Outcome::Ignored {
                code: 3,
                message: "too old".into()
            }]
        );
    }

    #[test]
    fn scrobble_params_are_indexed() {
        let batch = [crate::queue::tests::entry(1), crate::queue::tests::entry(2)];
        let params = scrobble_params(&batch);
        let get = |k: &str| {
            params
                .iter()
                .find(|(name, _)| name == k)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(get("artist[0]"), Some("Artist 1"));
        assert_eq!(get("track[1]"), Some("Track 2"));
        assert_eq!(get("album[1]"), Some("Album æ"));
        assert_eq!(get("duration[0]"), Some("200"));
        assert_eq!(get("timestamp[1]"), Some("1797000002"));
        assert_eq!(params.len(), 10);
    }

    #[test]
    fn string_error_codes_are_recognised() {
        assert!(matches!(
            parse_response(200, r#"{"error":"9","message":"Invalid session key"}"#),
            Err(Error::Api { code: 9, .. })
        ));
    }

    #[test]
    fn unmatched_scrobble_response_counts_as_accepted() {
        let odd: Value = serde_json::from_str(r#"{"scrobbles":{}}"#).unwrap();
        assert_eq!(parse_scrobble_outcomes(&odd, 2), vec![Outcome::Accepted; 2]);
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
