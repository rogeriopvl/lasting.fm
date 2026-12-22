# Scrobbling: events, eligibility, state machine

The scrobble state machine is the pure core of the daemon. It has **no macOS or
network dependencies** and never reads clocks itself: time is passed in. That
makes every requirement below unit-testable.

## 1. Input events

The listener (see [system.md](system.md)) turns OS notifications into `PlayerEvent`s.

| Event | Source | Payload |
|-------|--------|---------|
| `Playing(track)` | `playerInfo`, `Player State` = `Playing` [verified] | `TrackInfo` |
| `Paused(track)` | `playerInfo`, `Player State` = `Paused` [verified] | `TrackInfo` |
| `Stopped` | `playerInfo`, `Player State` = `Stopped` [verified] | — |
| `MusicQuit` | Music app terminated (SYS-45) | — |
| `Sleep` | System about to sleep (SYS-44) [verified] | — |
| `Wake` | System woke up (SYS-48) | — |

- **SCR-1** Each event MUST carry a monotonic instant and a wall-clock time captured
  **when the notification is received** on the listener thread, not when the worker
  processes it. Worker delays (e.g. a slow HTTP call) must not skew play time.
- **SCR-2** `TrackInfo` contains `name`, `artist`, `album` and `duration` (from
  `Total Time`, milliseconds); any of them may be absent. `userInfo` has no persistent
  ID, album artist or media-kind key (Q-2) [verified]; `Genre` and `Composer` are not
  used.
- **SCR-3** Values MUST be read via typed lookups (`NSString` / `NSNumber`); a key with
  an unexpected type is treated as absent.
- **SCR-4** A `playerInfo` notification with a missing or unknown `Player State` MUST be
  ignored (logged at debug level).
- **SCR-6** A `Playing` or `Paused` notification with neither `Name` nor `Artist` carries
  no track and MUST be ignored (logged at debug level). Music sends one to three of these
  (state only) right before the full event whenever playback starts or the source changes
  [verified]. `Stopped` always carries only the state and is never ignored.

### Observed notification behaviour [verified]

Recorded with `run --dump-events` on macOS 27.3 (M0 probes, 2026-12-17). The state machine
must be correct under all of these.

- Keys: `Album`, `Artist`, `Genre`, `Name`, `Player State`, `Total Time`, and sometimes
  `Composer`. Nothing else.
- Starting playback or changing source: 1–3 state-only events (`Stopped` / `Paused` /
  `Playing`), then the full `Playing` event, usually twice within ~100 ms.
- Every seek sends a duplicate `Playing` for the same track.
- Pause and resume can arrive as two events of opposite state a few ms apart (`Playing`
  then `Paused` on pause, `Paused` then `Playing` on resume).
- `Total Time` can change during a play of the same track, within the first ~25 s
  (seen: 177000 → 177293, 260000 → 260897, 483000 → 483307). Not every track does it.
- Repeat-one looping and restarting the track with ⏮ send **no** event (Q-1).
- Live radio: the station sends `Name` (station name) and `Player State` only, repeated
  whenever its metadata refreshes; a song on a live station sends `Name`, `Artist`,
  `Album` and `Genre` but **no** `Total Time` (Q-3).
- Quitting Music (⌘Q) sends a state-only `Stopped`, followed ~150 ms later by the app
  termination notification (Q-4).
- System sleep: the will-sleep notification reaches the headless daemon; ~0.6 s **later**
  Music sends `Playing` then `Paused` for the current track (Q-5).

### Track identity

- **SCR-5** Two `TrackInfo`s are the **same track** if `artist`, `name` and `album` are
  all exactly equal. `duration` is not part of identity, because Music corrects it during
  a play (D-14).
- **SCR-7** When an event for the same track carries a different `duration`, the current
  play keeps its progress and takes the new duration; its threshold and loop deadlines
  are recomputed from it, and any deadline already passed fires at once. Progress is
  capped at the new duration, so a correction causes at most one loop. If the new
  duration makes the track ineligible (SCR-10), including a same-track event without
  `Total Time`, the play is abandoned (→ `Idle`).

## 2. Eligibility

- **SCR-10** A track is **eligible** only if `name`, `artist` and `album` are non-empty
  after trimming whitespace, and `duration` is present and **greater than 30 000 ms**.
- **SCR-11** Radio, internet streams, podcasts and other non-music items MUST be
  ineligible. SCR-10 is sufficient (Q-3): live radio stations carry no `Artist`, `Album`
  or `Total Time`, and songs on live radio carry no `Total Time` [verified]. Podcasts play
  in the separate Podcasts app and never reach this daemon. Internet streams (File → Open
  Stream) and artist/song stations are untested; stations are expected to play ordinary
  catalogue tracks, which are scrobbled like any other music.
- **SCR-12** Ineligible tracks produce no output (no now-playing, no scrobble).

## 3. Thresholds and constants

| Name | Value |
|------|-------|
| `MIN_DURATION` | 30 s (exclusive) |
| `threshold(track)` | `min(duration / 2, 4 min)` |
| `PAUSE_EXPIRY` | 10 min |
| `LOOP_MARGIN` | 5 s |

- **SCR-13** These are compile-time constants in v1.

## 4. The play model

A **play** is one listening of one track. It holds:

- `track`: the `TrackInfo`
- `started_at`: wall-clock time the play began (becomes the scrobble timestamp)
- `played`: accumulated listening time (monotonic)
- `scrobbled`: whether this play has already produced a scrobble

Played time only grows while in the `Playing` state.

- **SCR-20** The scrobble timestamp is `started_at`, as UTC unix seconds.
- **SCR-21** A play produces **at most one** scrobble.
- **SCR-22** A play produces a `Scrobble` the moment `played >= threshold(track)`,
  driven by a deadline (§6), not by the next event.
- **SCR-23** The state machine also reports whether the current play (playing or paused)
  has already scrobbled. The scrobble is not sent while that is true (LFM-39), so that
  Last.fm does not list a track as played while still showing it as playing.

## 5. States and transitions

States: `Idle`, `Playing(play)`, `Paused(play, paused_at)`.

Outputs (effects returned to the caller; the state machine never does I/O):
`NowPlaying(track)` and `Scrobble(track, timestamp)`.

"New play" means: create a play with `started_at = now`, `played = 0`,
`scrobbled = false`, and emit `NowPlaying(track)`. If the new track is ineligible, go to
`Idle` with no output instead.

| State ↓ / Event → | `Playing(T)` | `Paused(T)` | `Stopped` / `MusicQuit` / `Sleep` / `Wake` |
|---|---|---|---|
| **Idle** | new play → `Playing` | stay `Idle` | stay `Idle` |
| **Playing(P)** | same track: ignore (SCR-30)<br>different: new play → `Playing` | same track: freeze `played` → `Paused`<br>different: abandon P → `Idle` | abandon P → `Idle` |
| **Paused(P)** | same track: resume P, emit `NowPlaying(T)` → `Playing`<br>different: new play → `Playing` | ignore | abandon P → `Idle` |

Deadline-driven transitions:

| State | Deadline | Action |
|-------|----------|--------|
| `Playing(P)`, not scrobbled | `played` reaches `threshold` | emit `Scrobble(P.track, P.started_at)`; mark scrobbled |
| `Playing(P)` | `played` reaches `duration + LOOP_MARGIN` | loop: new play of the same track (SCR-31) |
| `Paused(P)` | `now - paused_at` reaches `PAUSE_EXPIRY` | abandon P → `Idle` (SCR-32) |

- **SCR-30** `Playing(T)` for the track already playing is a duplicate (e.g. the second
  `Playing` after pause/resume, or the one sent on every seek [verified]) and MUST NOT
  start a new play.
- **SCR-31 (repeat-one)** When `played` exceeds `duration + LOOP_MARGIN` with no
  intervening event, the track is assumed to have looped. A new play of the same track
  starts. To keep accuracy, its `played` is set to the overshoot (`played - duration`) and
  its `started_at` to `now - overshoot`. Consequence (accepted, D-4): a backwards seek can
  make this fire early and lead to a second scrobble. Music sends no event on a loop or
  on a restart with ⏮ (Q-1) [verified], so a restart is indistinguishable from continued
  listening and simply keeps accumulating `played` (accepted, D-4).
- **SCR-32 (pause expiry)** A pause shorter than `PAUSE_EXPIRY` keeps the play; at
  exactly `PAUSE_EXPIRY` or later the play is abandoned. A later `Playing` of the same
  track is then a new play, which may scrobble again.
- **SCR-33 (sleep)** `Sleep` abandons the current play, whether or not it has
  scrobbled. Playback resuming after wake arrives as `Playing(T)` in `Idle`, so it starts
  a new play.
- **SCR-34** Abandoning a play that has not scrobbled discards it silently.
- **SCR-35 (wake)** `Wake` also abandons the current play (D-15). This drops the stale play
  created by the `Playing` + `Paused` pair Music sends just after `Sleep` [verified], which
  would otherwise resume later with a pre-sleep `started_at`. The `NowPlaying` that pair
  triggers before sleep is accepted (now-playing is best effort, LFM-22).

## 6. Time interface

- **SCR-40** The state machine exposes, conceptually:
  - `handle(event, mono_now, wall_now) -> Vec<Output>`
  - `next_deadline() -> Option<mono instant>`: `None` when `Idle`, so an idle daemon
    has no wake-ups.
  - `on_deadline(mono_now, wall_now) -> Vec<Output>`: processes every deadline that is
    due at `mono_now`.
- **SCR-41** Monotonic time is an abstract type in the core (e.g. milliseconds), so tests
  can drive it without real clocks.
- **SCR-43** Before handling an event stamped at `t`, every deadline due at or before `t`
  MUST be processed first, so ordering does not depend on worker latency. Conversely, the
  worker MUST hand over every event already received before firing deadlines: it calls
  `on_deadline` only when its wait times out, never because a deadline looks due. Time
  inside the state machine never runs backwards.
- **SCR-42** The sleep notification is delivered to the headless daemon (Q-5)
  [verified]. If one is ever missed, the monotonic clock does not advance during sleep,
  so the play behaves as if paused, and `Wake` (SCR-35) still abandons it.

## 7. Known limitations (accepted)

- **SCR-50** If the daemon starts while a track is already playing, that play is not
  tracked until the next event (Music emits nothing until state changes).
- **SCR-51** If Music dies without any event and SYS-45 also fails, the play continues
  accumulating and may scrobble or loop. SYS-45 exists to prevent this. A normal quit
  sends both `Stopped` and the termination notification (Q-4) [verified]; a crash is
  untested and accepted as is.

## 8. Scenarios (each maps to at least one unit test)

Track `A`: 300 s (threshold 150 s). Track `B`: 600 s (threshold 240 s). Track `S`:
20 s. Times are monotonic seconds.

| ID | Given | When | Then |
|----|-------|------|------|
| T-1 | Idle | `Playing(A)` at 0 | `NowPlaying(A)`; deadline at 150 |
| T-2 | Playing A since 0 | deadline at 150 | `Scrobble(A, started_at)` |
| T-3 | Playing A since 0 | `Paused(A)` at 100, `Playing(A)` at 160 | `NowPlaying(A)` on resume; scrobble at 210; one scrobble total |
| T-4 | Playing A since 0 | `Paused(A)` at 100, nothing for 600 s | at 700 → Idle; no scrobble |
| T-5 | Paused A (played 100) expired → Idle | `Playing(A)` | new play; scrobble after a further 150 s |
| T-6 | Playing B since 0, scrobbled at 240 | `Paused(B)` at 300, `Playing(B)` at 400 | no second scrobble for this play |
| T-7 | Playing A since 0 | `Playing(A)` at 50 (duplicate) | no output; deadline still at 150 |
| T-8 | Playing A since 0 | `Playing(B)` at 100 | A discarded (no scrobble); `NowPlaying(B)` |
| T-9 | Idle | `Playing(S)` | no output; stays Idle |
| T-10 | Idle | `Playing` with empty album, or no `Total Time` | no output |
| T-11 | Playing A since 0 (wall start W) | no events | `Scrobble(A, W)` at 150; loop at 305 → new play, `NowPlaying(A)`, timestamp `W'` with `W' = wall(305) - 5`; the new play starts with `played` = 5 (SCR-31), so it scrobbles again at 450 |
| T-12 | Playing A since 0 | `Sleep` at 100 | Idle; no scrobble; later `Playing(A)` → new play |
| T-13 | Playing A since 0 | `Stopped` / `MusicQuit` at 100 | Idle; no scrobble |
| T-14 | Track 600 s | — | threshold = 240 s (4-minute cap) |
| T-15 | Track exactly 30 s | `Playing` | ineligible |
| T-16 | Paused A at 100 | `Playing(B)` at 120 | `NowPlaying(B)`; A discarded |
| T-17 | Playing A since 0 | `Paused(B)` at 50 | Idle; A discarded |
| T-18 | Idle | — | `next_deadline() == None` |
| T-19 | Paused A at 100 | `Playing(A)` at exactly 700 (expiry instant) | Expired: new play (deadline processed first) |
| T-20 | Playing A since 0 | `Playing(A)` at 20 with duration 301 s | no output; same play kept; scrobble deadline moves to 150.5 (`min(301/2, 240)`); loop deadline moves to 306 |
| T-21 | Playing A since 0 | `Playing` / `Paused` with no `Name` and no `Artist` at 50 | ignored; no output; deadline still at 150 |
| T-22 | Playing A since 0 | `Playing` with only `Name` (radio station) at 50 | A discarded; Idle; no output |
| T-23 | Playing A since 0 | `Sleep` at 100, `Playing(A)` at 100.6, `Paused(A)` at 100.6, `Wake` at 200 | `NowPlaying(A)` at 100.6; Idle after `Wake`; no scrobble; later `Playing(A)` → new play |
| T-24 | Playing A since 0 | `Paused(A)` at 100, `Playing(A)` at 100.004 (opposite-state pair on resume) | play kept; `NowPlaying(A)` on resume; scrobble at 150.004 |
| T-25 | Playing A since 0, scrobbled at 150 | duplicate `Playing(A)`, pause and resume; then a new track, `Stopped`, `MusicQuit`, `Sleep`, a loop or pause expiry | still in a scrobbled play after the first group (SCR-23); no longer after any of the second |
