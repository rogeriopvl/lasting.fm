//! The worker thread (SYS-40, SYS-41): owns the state machine and performs its outputs.
//!
//! M2: outputs are only logged.

use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Duration;

use crate::clock;
use crate::keychain;
use crate::scrobble::{Mono, Output, PlayerEvent, Scrobbler, Track, TrackInfo, Wall};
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
pub fn run(rx: Receiver<Msg>) {
    // SYS-13: credentials are read once, at start. Used for sending from M4 on.
    match keychain::load() {
        Ok(Some(creds)) => info!("authenticated as {}", creds.username),
        Ok(None) => warn!("not authenticated: run `lastingfm auth`"),
        Err(e) => error!("cannot read credentials: {e}"),
    }
    let mut machine = Scrobbler::new();
    loop {
        // SYS-41: block until the next event or the next deadline, with no periodic ticks.
        // Deadlines fire only on a timeout, so events already queued always go first
        // (SCR-43).
        let msg = match machine.next_deadline() {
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
            None => machine.on_deadline(clock::mono_now(), clock::wall_now()),
        };
        for output in outputs {
            perform(output);
        }
    }
}

fn perform(output: Output) {
    match output {
        Output::NowPlaying(track) => debug!("now playing: {}", describe_track(&track)),
        Output::Scrobble { track, timestamp } => {
            info!("scrobble: {} @ {timestamp}", describe_track(&track))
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
