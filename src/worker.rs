//! The worker thread (SYS-40, SYS-41): owns the state machine, the queue and the Last.fm
//! client, and performs the state machine's outputs.

use std::path::Path;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Duration;

use crate::clock;
use crate::keychain;
use crate::lastfm::Client;
use crate::queue::{Entry, Queue};
use crate::scrobble::{Mono, Output, PlayerEvent, Scrobbler, Track, TrackInfo, Wall};
use crate::status::StatusFile;
use crate::submit::Submitter;
use crate::{debug, error, info, warn};

/// An event stamped when the notification was received, on the listener thread (SCR-1).
#[derive(Debug)]
pub struct Stamped {
    pub event: PlayerEvent,
    pub mono: Mono,
    pub wall: Wall,
}

#[derive(Debug)]
pub enum Msg {
    Event(Stamped),
    /// A notification the listener dropped (SCR-4), logged here to keep I/O off the main
    /// thread.
    Ignored(String),
}

/// Runs until every sender is gone.
pub fn run(rx: Receiver<Msg>, data_dir: &Path) {
    // SYS-13: credentials are read once, at start.
    let client = match keychain::load() {
        Ok(Some(creds)) => {
            info!("authenticated as {}", creds.username);
            Some(Client::new(
                &creds.api_key,
                &creds.api_secret,
                Some(&creds.session_key),
            ))
        }
        Ok(None) => {
            warn!("not authenticated: scrobbles are queued until you run `lastingfm auth`");
            None
        }
        Err(e) => {
            error!("cannot read credentials, scrobbles are queued: {e}");
            None
        }
    };
    let (queue, problem) = Queue::load(data_dir.join("queue.json"));
    if let Some(problem) = problem {
        error!("{problem}");
    }
    if !queue.is_empty() {
        info!("{} queued scrobble(s) from before", queue.entries().len());
    }
    let (status, problem) =
        StatusFile::start(data_dir.join("status.json"), clock::wall_now() / 1000);
    if let Some(e) = problem {
        error!("cannot save the status file: {e}");
    }
    let mut submitter = Submitter::new(queue, client, status);
    submitter.flush(clock::mono_now()); // LFM-34

    let mut machine = Scrobbler::new();
    loop {
        // SYS-41: block until the next event or the earliest deadline (state machine or
        // retry), with no periodic ticks. Deadlines fire only on a timeout, so events
        // already queued always go first (SCR-43).
        let deadline = [machine.next_deadline(), submitter.retry_deadline()]
            .into_iter()
            .flatten()
            .min();
        let msg = match deadline {
            None => match rx.recv() {
                Ok(msg) => Some(msg),
                Err(_) => return,
            },
            Some(deadline) => {
                let wait = deadline.saturating_sub(clock::mono_now());
                match rx.recv_timeout(Duration::from_millis(wait)) {
                    Ok(msg) => Some(msg),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
        };
        let outputs = match msg {
            Some(Msg::Event(stamped)) => {
                debug!("event: {}", describe_event(&stamped.event));
                machine.handle(stamped.event, stamped.mono, stamped.wall)
            }
            Some(Msg::Ignored(reason)) => {
                debug!("ignored notification: {reason}");
                continue;
            }
            None => {
                let now = clock::mono_now();
                let outputs = machine.on_deadline(now, clock::wall_now());
                submitter.on_timer(now);
                outputs
            }
        };
        for output in outputs {
            match output {
                Output::NowPlaying(track) => {
                    debug!("now playing: {}", describe_track(&track));
                    submitter.now_playing(&track);
                }
                Output::Scrobble { track, timestamp } => {
                    info!("scrobble: {} @ {timestamp}", describe_track(&track));
                    submitter.enqueue(Entry::new(&track, timestamp), clock::mono_now());
                }
            }
        }
        // SCR-23: after the outputs, so the next track's now-playing goes out first and the
        // finished one is never shown as both playing and played.
        if !machine.in_scrobbled_play() {
            submitter.release(clock::mono_now());
        }
    }
}

fn describe_track(t: &Track) -> String {
    format!(
        "{} - {} [{}] ({} s)",
        t.artist,
        t.name,
        t.album,
        t.duration_ms / 1000
    )
}

fn describe_event(e: &PlayerEvent) -> String {
    let info = |i: &TrackInfo| {
        let field = |v: &Option<String>| v.as_deref().unwrap_or("?").to_owned();
        let duration = i
            .duration_ms
            .map_or("?".to_owned(), |d| format!("{} ms", d));
        format!(
            "{} - {} [{}] ({duration})",
            field(&i.artist),
            field(&i.name),
            field(&i.album)
        )
    };
    match e {
        PlayerEvent::Playing(i) => format!("Playing {}", info(i)),
        PlayerEvent::Paused(i) => format!("Paused {}", info(i)),
        other => format!("{other:?}"),
    }
}
