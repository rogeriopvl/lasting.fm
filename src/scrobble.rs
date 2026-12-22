//! The scrobble state machine: the pure core (spec/scrobbling.md, SCR-*).
//!
//! No macOS, network or clock access. Time is passed in as plain milliseconds (SCR-41):
//! `Mono` for durations and deadlines, `Wall` for scrobble timestamps.

/// Monotonic time in milliseconds; the origin is arbitrary.
pub type Mono = u64;
/// Wall-clock time in milliseconds since the Unix epoch (UTC).
pub type Wall = u64;

/// Tracks this long or shorter are never scrobbled (SCR-10).
pub const MIN_DURATION_MS: u64 = 30_000;
/// The scrobble threshold is half the duration, capped at 4 minutes (D-3).
pub const THRESHOLD_CAP_MS: u64 = 240_000;
/// A pause this long abandons the play (SCR-32).
pub const PAUSE_EXPIRY_MS: u64 = 600_000;
/// Played time beyond the duration before a loop is assumed (SCR-31).
pub const LOOP_MARGIN_MS: u64 = 5_000;

/// Track metadata as reported by Music; any field may be missing (SCR-2).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrackInfo {
    pub name: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub duration_ms: Option<u64>,
}

/// An eligible track (SCR-10): every field present.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Track {
    pub name: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: u64,
}

impl TrackInfo {
    /// SCR-6: an event with neither `Name` nor `Artist` carries no track.
    fn carries_track(&self) -> bool {
        self.name.is_some() || self.artist.is_some()
    }

    /// SCR-10: `Some` only if the track may be scrobbled.
    pub fn eligible(&self) -> Option<Track> {
        let field = |v: &Option<String>| v.clone().filter(|s| !s.trim().is_empty());
        Some(Track {
            name: field(&self.name)?,
            artist: field(&self.artist)?,
            album: field(&self.album)?,
            duration_ms: self.duration_ms.filter(|&d| d > MIN_DURATION_MS)?,
        })
    }

    /// SCR-5: same track if artist, name and album are exactly equal.
    fn is_same_track(&self, track: &Track) -> bool {
        self.artist.as_deref() == Some(track.artist.as_str())
            && self.name.as_deref() == Some(track.name.as_str())
            && self.album.as_deref() == Some(track.album.as_str())
    }
}

/// `min(duration / 2, 4 min)` (D-3).
pub fn threshold(duration_ms: u64) -> u64 {
    (duration_ms / 2).min(THRESHOLD_CAP_MS)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlayerEvent {
    Playing(TrackInfo),
    Paused(TrackInfo),
    Stopped,
    MusicQuit,
    Sleep,
    Wake,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Output {
    NowPlaying(Track),
    /// `timestamp` is when the play started, in UTC unix seconds (SCR-20).
    Scrobble {
        track: Track,
        timestamp: u64,
    },
}

/// One listening of one track (spec §4).
#[derive(Debug)]
struct Play {
    track: Track,
    started_at: Wall,
    /// Played time accumulated before the current `Playing` stretch.
    played: u64,
    scrobbled: bool,
}

#[derive(Debug, Default)]
enum State {
    #[default]
    Idle,
    Playing {
        play: Play,
        since: Mono,
    },
    Paused {
        play: Play,
        paused_at: Mono,
    },
}

#[derive(Clone, Copy, Debug)]
enum Deadline {
    Scrobble,
    Loop,
    PauseExpiry,
}

#[derive(Debug, Default)]
pub struct Scrobbler {
    state: State,
    /// Latest instant processed; time never runs backwards inside the machine.
    clock: Mono,
}

impl Scrobbler {
    pub fn new() -> Self {
        Self::default()
    }

    /// Handles one event stamped at `now` / `wall` (SCR-40). Deadlines due at or before
    /// `now` are processed first (SCR-43).
    pub fn handle(&mut self, event: PlayerEvent, now: Mono, wall: Wall) -> Vec<Output> {
        let mut out = Vec::new();
        self.process_due(now, wall, &mut out);
        let now = self.clock;
        self.apply(event, now, wall, &mut out);
        // A duration change (SCR-7) can make a deadline due immediately.
        self.process_due(now, wall, &mut out);
        out
    }

    /// The next instant at which `on_deadline` must be called; `None` when idle (SCR-40).
    pub fn next_deadline(&self) -> Option<Mono> {
        self.next().map(|(at, _)| at.max(self.clock))
    }

    /// True while the current play, playing or paused, has already produced its scrobble:
    /// sending it must wait until this turns false (SCR-23).
    pub fn in_scrobbled_play(&self) -> bool {
        match &self.state {
            State::Idle => false,
            State::Playing { play, .. } | State::Paused { play, .. } => play.scrobbled,
        }
    }

    /// Processes every deadline due at or before `now` (SCR-40).
    ///
    /// Callers must hand over every event already received before calling this (SCR-43):
    /// with `mpsc`, call it only when `recv_timeout` times out. Time inside the machine never
    /// runs backwards, so an event stamped before an earlier `on_deadline` is treated as
    /// happening at that later instant.
    pub fn on_deadline(&mut self, now: Mono, wall: Wall) -> Vec<Output> {
        let mut out = Vec::new();
        self.process_due(now, wall, &mut out);
        out
    }

    fn next(&self) -> Option<(Mono, Deadline)> {
        match &self.state {
            State::Idle => None,
            State::Playing { play, since } => {
                let remaining = |target: u64| since + target.saturating_sub(play.played);
                let loop_at = remaining(play.track.duration_ms + LOOP_MARGIN_MS);
                if !play.scrobbled {
                    let scrobble_at = remaining(threshold(play.track.duration_ms));
                    if scrobble_at <= loop_at {
                        return Some((scrobble_at, Deadline::Scrobble));
                    }
                }
                Some((loop_at, Deadline::Loop))
            }
            State::Paused { paused_at, .. } => {
                Some((paused_at + PAUSE_EXPIRY_MS, Deadline::PauseExpiry))
            }
        }
    }

    /// Fires due deadlines in time order, each at its own instant, so a late call still
    /// produces the right outputs and timestamps.
    fn process_due(&mut self, now: Mono, wall: Wall, out: &mut Vec<Output>) {
        let now = now.max(self.clock);
        while let Some((at, deadline)) = self.next() {
            if at > now {
                break;
            }
            let at = at.max(self.clock);
            self.clock = at;
            self.fire(deadline, at, wall.saturating_sub(now - at), out);
        }
        self.clock = now;
    }

    fn fire(&mut self, deadline: Deadline, at: Mono, wall: Wall, out: &mut Vec<Output>) {
        match (deadline, std::mem::take(&mut self.state)) {
            (Deadline::Scrobble, State::Playing { mut play, since }) => {
                play.scrobbled = true;
                out.push(Output::Scrobble {
                    track: play.track.clone(),
                    timestamp: play.started_at / 1000,
                });
                self.state = State::Playing { play, since };
            }
            // SCR-31: the track looped; the overshoot already belongs to the new play.
            (Deadline::Loop, State::Playing { play, since }) => {
                let played = play.played + (at - since);
                let overshoot = played.saturating_sub(play.track.duration_ms);
                out.push(Output::NowPlaying(play.track.clone()));
                self.state = State::Playing {
                    play: Play {
                        track: play.track,
                        started_at: wall.saturating_sub(overshoot),
                        played: overshoot,
                        scrobbled: false,
                    },
                    since: at,
                };
            }
            // SCR-32: the pause expired; the play is abandoned.
            (Deadline::PauseExpiry, State::Paused { .. }) => {}
            (_, state) => self.state = state,
        }
    }

    fn apply(&mut self, event: PlayerEvent, now: Mono, wall: Wall, out: &mut Vec<Output>) {
        let state = std::mem::take(&mut self.state);
        self.state = match (event, state) {
            // SCR-33, SCR-35, SCR-51: abandon whatever is in progress.
            (
                PlayerEvent::Stopped
                | PlayerEvent::MusicQuit
                | PlayerEvent::Sleep
                | PlayerEvent::Wake,
                _,
            ) => State::Idle,

            // SCR-6: no track in the event; nothing changes.
            (PlayerEvent::Playing(info) | PlayerEvent::Paused(info), state)
                if !info.carries_track() =>
            {
                state
            }

            (PlayerEvent::Playing(info), State::Playing { mut play, since })
                if info.is_same_track(&play.track) =>
            {
                // SCR-30: a duplicate, but it may correct the duration (SCR-7). Progress is
                // banked first so the correction can cap it.
                play.played += now - since;
                if update_duration(&mut play, &info) {
                    State::Playing { play, since: now }
                } else {
                    State::Idle
                }
            }
            (PlayerEvent::Playing(info), State::Paused { mut play, .. })
                if info.is_same_track(&play.track) =>
            {
                // Resume within the expiry window: the same play continues.
                if update_duration(&mut play, &info) {
                    out.push(Output::NowPlaying(play.track.clone()));
                    State::Playing { play, since: now }
                } else {
                    State::Idle
                }
            }
            (PlayerEvent::Playing(info), _) => new_play(&info, now, wall, out),

            (PlayerEvent::Paused(info), State::Playing { mut play, since })
                if info.is_same_track(&play.track) =>
            {
                play.played += now - since;
                if update_duration(&mut play, &info) {
                    State::Paused {
                        play,
                        paused_at: now,
                    }
                } else {
                    State::Idle
                }
            }
            (
                PlayerEvent::Paused(info),
                State::Paused {
                    mut play,
                    paused_at,
                },
            ) => {
                if !info.is_same_track(&play.track) || update_duration(&mut play, &info) {
                    State::Paused { play, paused_at }
                } else {
                    State::Idle
                }
            }
            // Paused for another track, or while idle: nothing to keep.
            (PlayerEvent::Paused(_), State::Playing { .. } | State::Idle) => State::Idle,
        };
    }
}

/// "New play" (spec §5): eligible tracks start a play and emit `NowPlaying`.
fn new_play(info: &TrackInfo, now: Mono, wall: Wall, out: &mut Vec<Output>) -> State {
    match info.eligible() {
        Some(track) => {
            out.push(Output::NowPlaying(track.clone()));
            State::Playing {
                play: Play {
                    track,
                    started_at: wall,
                    played: 0,
                    scrobbled: false,
                },
                since: now,
            }
        }
        None => State::Idle,
    }
}

/// SCR-7: takes a corrected duration for the same track, capping banked progress at it so
/// a correction causes at most one loop. `play.played` must include all progress so far.
/// Returns `false` if the track is no longer eligible (including a missing duration), in
/// which case the play must be abandoned.
fn update_duration(play: &mut Play, info: &TrackInfo) -> bool {
    if info.duration_ms == Some(play.track.duration_ms) {
        return true;
    }
    match info.eligible() {
        Some(track) => {
            play.track.duration_ms = track.duration_ms;
            play.played = play.played.min(track.duration_ms);
            true
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Wall-clock time at monotonic 0.
    const W0: Wall = 1_797_000_000_000;

    fn ms(secs: f64) -> Mono {
        (secs * 1000.0).round() as Mono
    }

    fn wall(secs: f64) -> Wall {
        W0 + ms(secs)
    }

    fn info(name: &str, secs: u64) -> TrackInfo {
        TrackInfo {
            name: Some(name.into()),
            artist: Some(format!("{name} artist")),
            album: Some(format!("{name} album")),
            duration_ms: Some(secs * 1000),
        }
    }

    fn a() -> TrackInfo {
        info("A", 300)
    }
    fn b() -> TrackInfo {
        info("B", 600)
    }
    fn s() -> TrackInfo {
        info("S", 20)
    }

    fn track(i: &TrackInfo) -> Track {
        i.eligible().expect("test track is eligible")
    }

    fn now_playing(i: &TrackInfo) -> Output {
        Output::NowPlaying(track(i))
    }

    fn scrobble(i: &TrackInfo, started: Wall) -> Output {
        Output::Scrobble {
            track: track(i),
            timestamp: started / 1000,
        }
    }

    /// Drives the machine with seconds on a shared timeline (wall = W0 + mono).
    struct H(Scrobbler);

    impl H {
        fn new() -> Self {
            H(Scrobbler::new())
        }
        fn ev(&mut self, e: PlayerEvent, t: f64) -> Vec<Output> {
            self.0.handle(e, ms(t), wall(t))
        }
        fn tick(&mut self, t: f64) -> Vec<Output> {
            self.0.on_deadline(ms(t), wall(t))
        }
        fn deadline(&self) -> Option<Mono> {
            self.0.next_deadline()
        }
        /// Playing A since 0.
        fn playing_a() -> Self {
            let mut h = H::new();
            assert_eq!(
                h.ev(PlayerEvent::Playing(a()), 0.0),
                vec![now_playing(&a())]
            );
            h
        }
    }

    #[test]
    fn t01_idle_playing_starts_a_play() {
        let h = H::playing_a();
        assert_eq!(h.deadline(), Some(ms(150.0)));
    }

    #[test]
    fn t02_scrobbles_at_threshold() {
        let mut h = H::playing_a();
        assert_eq!(h.tick(149.999), vec![]);
        assert_eq!(h.tick(150.0), vec![scrobble(&a(), wall(0.0))]);
    }

    #[test]
    fn t03_pause_and_resume_continue_the_play() {
        let mut h = H::playing_a();
        assert_eq!(h.ev(PlayerEvent::Paused(a()), 100.0), vec![]);
        assert_eq!(
            h.ev(PlayerEvent::Playing(a()), 160.0),
            vec![now_playing(&a())]
        );
        assert_eq!(h.deadline(), Some(ms(210.0)));
        assert_eq!(h.tick(210.0), vec![scrobble(&a(), wall(0.0))]);
        assert_eq!(h.tick(300.0), vec![], "one scrobble total");
    }

    #[test]
    fn t04_pause_expires_after_ten_minutes() {
        let mut h = H::playing_a();
        h.ev(PlayerEvent::Paused(a()), 100.0);
        assert_eq!(h.deadline(), Some(ms(700.0)));
        assert_eq!(h.tick(700.0), vec![]);
        assert_eq!(h.deadline(), None);
    }

    #[test]
    fn t05_playing_after_expiry_is_a_new_play() {
        let mut h = H::playing_a();
        h.ev(PlayerEvent::Paused(a()), 100.0);
        h.tick(700.0);
        assert_eq!(
            h.ev(PlayerEvent::Playing(a()), 800.0),
            vec![now_playing(&a())]
        );
        assert_eq!(h.deadline(), Some(ms(950.0)));
        assert_eq!(h.tick(950.0), vec![scrobble(&a(), wall(800.0))]);
    }

    #[test]
    fn t06_resume_after_scrobble_does_not_scrobble_again() {
        let mut h = H::new();
        h.ev(PlayerEvent::Playing(b()), 0.0);
        assert_eq!(h.tick(240.0), vec![scrobble(&b(), wall(0.0))]);
        h.ev(PlayerEvent::Paused(b()), 300.0);
        assert_eq!(
            h.ev(PlayerEvent::Playing(b()), 400.0),
            vec![now_playing(&b())]
        );
        // Played 300 s; only the loop (at played = 605 s) remains.
        assert_eq!(h.deadline(), Some(ms(705.0)));
        assert_eq!(h.tick(704.999), vec![]);
    }

    #[test]
    fn t07_duplicate_playing_is_ignored() {
        let mut h = H::playing_a();
        assert_eq!(h.ev(PlayerEvent::Playing(a()), 50.0), vec![]);
        assert_eq!(h.deadline(), Some(ms(150.0)));
    }

    #[test]
    fn t08_different_track_discards_the_play() {
        let mut h = H::playing_a();
        assert_eq!(
            h.ev(PlayerEvent::Playing(b()), 100.0),
            vec![now_playing(&b())]
        );
        assert_eq!(h.deadline(), Some(ms(340.0)));
        assert_eq!(h.tick(340.0), vec![scrobble(&b(), wall(100.0))]);
    }

    #[test]
    fn t09_short_track_is_ignored() {
        let mut h = H::new();
        assert_eq!(h.ev(PlayerEvent::Playing(s()), 0.0), vec![]);
        assert_eq!(h.deadline(), None);
    }

    #[test]
    fn t10_incomplete_metadata_is_ignored() {
        let mut h = H::new();
        let no_album = TrackInfo {
            album: Some("  ".into()),
            ..a()
        };
        let no_duration = TrackInfo {
            duration_ms: None,
            ..a()
        };
        assert_eq!(h.ev(PlayerEvent::Playing(no_album), 0.0), vec![]);
        assert_eq!(h.ev(PlayerEvent::Playing(no_duration), 1.0), vec![]);
        assert_eq!(h.deadline(), None);
    }

    #[test]
    fn t11_repeat_one_loops_and_scrobbles_again() {
        let mut h = H::playing_a();
        assert_eq!(h.tick(150.0), vec![scrobble(&a(), wall(0.0))]);
        assert_eq!(h.deadline(), Some(ms(305.0)));
        assert_eq!(h.tick(305.0), vec![now_playing(&a())]);
        assert_eq!(h.tick(449.999), vec![]);
        assert_eq!(h.tick(450.0), vec![scrobble(&a(), wall(305.0) - 5_000)]);
    }

    #[test]
    fn t11_late_deadline_call_catches_up_in_order() {
        let mut h = H::playing_a();
        assert_eq!(
            h.tick(460.0),
            vec![
                scrobble(&a(), wall(0.0)),
                now_playing(&a()),
                scrobble(&a(), wall(300.0)),
            ]
        );
    }

    #[test]
    fn t12_sleep_abandons_the_play() {
        let mut h = H::playing_a();
        assert_eq!(h.ev(PlayerEvent::Sleep, 100.0), vec![]);
        assert_eq!(h.deadline(), None);
        assert_eq!(
            h.ev(PlayerEvent::Playing(a()), 200.0),
            vec![now_playing(&a())]
        );
        assert_eq!(h.deadline(), Some(ms(350.0)));
    }

    #[test]
    fn t13_stop_or_quit_abandons_the_play() {
        for event in [PlayerEvent::Stopped, PlayerEvent::MusicQuit] {
            let mut h = H::playing_a();
            assert_eq!(h.ev(event, 100.0), vec![]);
            assert_eq!(h.deadline(), None);
        }
    }

    #[test]
    fn t14_threshold_is_capped_at_four_minutes() {
        assert_eq!(threshold(600_000), 240_000);
        assert_eq!(threshold(300_000), 150_000);
    }

    #[test]
    fn t15_thirty_seconds_is_too_short() {
        let mut h = H::new();
        assert_eq!(h.ev(PlayerEvent::Playing(info("X", 30)), 0.0), vec![]);
        assert_eq!(h.deadline(), None);
        assert_eq!(info("X", 30).eligible(), None);
        let just_over = TrackInfo {
            duration_ms: Some(30_001),
            ..info("X", 30)
        };
        assert!(just_over.eligible().is_some());
    }

    #[test]
    fn t16_other_track_while_paused_starts_a_new_play() {
        let mut h = H::playing_a();
        h.ev(PlayerEvent::Paused(a()), 100.0);
        assert_eq!(
            h.ev(PlayerEvent::Playing(b()), 120.0),
            vec![now_playing(&b())]
        );
        assert_eq!(h.deadline(), Some(ms(360.0)));
    }

    #[test]
    fn t17_pause_of_another_track_abandons_the_play() {
        let mut h = H::playing_a();
        assert_eq!(h.ev(PlayerEvent::Paused(b()), 50.0), vec![]);
        assert_eq!(h.deadline(), None);
    }

    #[test]
    fn t18_idle_has_no_deadline() {
        assert_eq!(H::new().deadline(), None);
    }

    #[test]
    fn t19_expiry_is_processed_before_the_event() {
        let mut h = H::playing_a();
        h.ev(PlayerEvent::Paused(a()), 100.0);
        assert_eq!(
            h.ev(PlayerEvent::Playing(a()), 700.0),
            vec![now_playing(&a())]
        );
        // A new play: the full threshold is needed again.
        assert_eq!(h.deadline(), Some(ms(850.0)));
        assert_eq!(h.tick(850.0), vec![scrobble(&a(), wall(700.0))]);
    }

    #[test]
    fn t19_resume_just_before_expiry_continues_the_play() {
        let mut h = H::playing_a();
        h.ev(PlayerEvent::Paused(a()), 100.0);
        assert_eq!(
            h.ev(PlayerEvent::Playing(a()), 699.999),
            vec![now_playing(&a())]
        );
        assert_eq!(h.deadline(), Some(ms(749.999)));
    }

    #[test]
    fn t20_duration_correction_keeps_the_play() {
        let mut h = H::playing_a();
        let corrected = TrackInfo {
            duration_ms: Some(301_000),
            ..a()
        };
        assert_eq!(h.ev(PlayerEvent::Playing(corrected.clone()), 20.0), vec![]);
        assert_eq!(h.deadline(), Some(ms(150.5)));
        assert_eq!(h.tick(150.5), vec![scrobble(&corrected, wall(0.0))]);
        assert_eq!(h.deadline(), Some(ms(306.0)));
    }

    #[test]
    fn t20_duration_correction_past_threshold_scrobbles_at_once() {
        let mut h = H::playing_a();
        let shorter = TrackInfo {
            duration_ms: Some(100_000),
            ..a()
        };
        assert_eq!(
            h.ev(PlayerEvent::Playing(shorter.clone()), 60.0),
            vec![scrobble(&shorter, wall(0.0))]
        );
    }

    #[test]
    fn t20_large_duration_cut_loops_at_most_once() {
        let mut h = H::playing_a();
        let cut = TrackInfo {
            duration_ms: Some(31_000),
            ..a()
        };
        // Only the scrobble already due at 150; progress is capped at 31 s.
        assert_eq!(
            h.ev(PlayerEvent::Playing(cut.clone()), 290.0),
            vec![scrobble(&a(), wall(0.0))]
        );
        assert_eq!(h.deadline(), Some(ms(295.0)));
        assert_eq!(h.tick(295.0), vec![now_playing(&cut)]);
        assert_eq!(h.deadline(), Some(ms(295.0 + 15.5 - 5.0)));
    }

    #[test]
    fn t20_missing_duration_for_same_track_abandons_the_play() {
        let mut h = H::playing_a();
        let no_duration = TrackInfo {
            duration_ms: None,
            ..a()
        };
        assert_eq!(h.ev(PlayerEvent::Playing(no_duration), 10.0), vec![]);
        assert_eq!(h.deadline(), None);
    }

    #[test]
    fn t20_duration_correction_to_ineligible_abandons_the_play() {
        let mut h = H::playing_a();
        let short = TrackInfo {
            duration_ms: Some(20_000),
            ..a()
        };
        assert_eq!(h.ev(PlayerEvent::Playing(short), 10.0), vec![]);
        assert_eq!(h.deadline(), None);
    }

    #[test]
    fn t21_events_without_a_track_are_ignored() {
        let mut h = H::playing_a();
        let empty = TrackInfo::default();
        assert_eq!(h.ev(PlayerEvent::Playing(empty.clone()), 50.0), vec![]);
        assert_eq!(h.ev(PlayerEvent::Paused(empty.clone()), 51.0), vec![]);
        assert_eq!(h.deadline(), Some(ms(150.0)));

        // Also while paused: the pause is kept.
        h.ev(PlayerEvent::Paused(a()), 60.0);
        assert_eq!(h.ev(PlayerEvent::Playing(empty), 61.0), vec![]);
        assert_eq!(h.deadline(), Some(ms(660.0)));
    }

    #[test]
    fn t22_station_name_only_abandons_the_play() {
        let mut h = H::playing_a();
        let station = TrackInfo {
            name: Some("Radio Comercial".into()),
            ..TrackInfo::default()
        };
        assert_eq!(h.ev(PlayerEvent::Playing(station), 50.0), vec![]);
        assert_eq!(h.deadline(), None);
    }

    #[test]
    fn t23_wake_drops_the_play_music_starts_after_sleep() {
        let mut h = H::playing_a();
        assert_eq!(h.ev(PlayerEvent::Sleep, 100.0), vec![]);
        assert_eq!(
            h.ev(PlayerEvent::Playing(a()), 100.6),
            vec![now_playing(&a())]
        );
        assert_eq!(h.ev(PlayerEvent::Paused(a()), 100.6), vec![]);
        assert_eq!(h.ev(PlayerEvent::Wake, 200.0), vec![]);
        assert_eq!(h.deadline(), None);
        assert_eq!(
            h.ev(PlayerEvent::Playing(a()), 300.0),
            vec![now_playing(&a())]
        );
        assert_eq!(h.tick(450.0), vec![scrobble(&a(), wall(300.0))]);
    }

    #[test]
    fn t24_opposite_state_pair_on_resume_keeps_the_play() {
        let mut h = H::playing_a();
        assert_eq!(h.ev(PlayerEvent::Paused(a()), 100.0), vec![]);
        assert_eq!(
            h.ev(PlayerEvent::Playing(a()), 100.004),
            vec![now_playing(&a())]
        );
        assert_eq!(h.tick(150.003), vec![]);
        assert_eq!(h.tick(150.004), vec![scrobble(&a(), wall(0.0))]);
    }

    #[test]
    fn t25_scrobbled_play_lasts_until_the_play_ends() {
        let scrobbled = || {
            let mut h = H::playing_a();
            assert!(!h.0.in_scrobbled_play());
            h.tick(150.0);
            assert!(h.0.in_scrobbled_play());
            h
        };
        // A pause and resume, or a duplicate event, is still the same play.
        let mut h = scrobbled();
        h.ev(PlayerEvent::Playing(a()), 160.0);
        assert!(h.0.in_scrobbled_play());
        h.ev(PlayerEvent::Paused(a()), 200.0);
        assert!(h.0.in_scrobbled_play());
        h.ev(PlayerEvent::Playing(a()), 260.0);
        assert!(h.0.in_scrobbled_play());

        for event in [
            PlayerEvent::Playing(b()),
            PlayerEvent::Playing(s()),
            PlayerEvent::Stopped,
            PlayerEvent::MusicQuit,
            PlayerEvent::Sleep,
        ] {
            let mut h = scrobbled();
            h.ev(event, 200.0);
            assert!(!h.0.in_scrobbled_play());
        }
        // Repeat-one: the loop starts a new play.
        let mut h = scrobbled();
        h.tick(305.0);
        assert!(!h.0.in_scrobbled_play());
        // The pause expires.
        let mut h = scrobbled();
        h.ev(PlayerEvent::Paused(a()), 200.0);
        h.tick(800.0);
        assert!(!h.0.in_scrobbled_play());
    }

    #[test]
    fn scrobble_timestamp_is_unix_seconds() {
        let mut h = H::new();
        h.0.handle(PlayerEvent::Playing(a()), 0, 1_797_000_000_999);
        let out = h.0.on_deadline(150_000, 1_797_000_150_999);
        assert_eq!(out, vec![scrobble(&a(), 1_797_000_000_999)]);
        let Output::Scrobble { timestamp, .. } = &out[0] else {
            unreachable!()
        };
        assert_eq!(*timestamp, 1_797_000_000);
    }
}
