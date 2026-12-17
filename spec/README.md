# lasting.fm — Specification

This folder is the **source of truth for behaviour**. Code and tests follow the
spec; if they disagree, either the code is wrong or the spec gets amended first.

| File | Covers |
|------|--------|
| [README.md](README.md) | Scope, conventions, decision log, open questions |
| [scrobbling.md](scrobbling.md) | Input events, track eligibility, the scrobble state machine (pure core) |
| [lastfm.md](lastfm.md) | Last.fm auth, signing, now-playing, scrobbling, offline queue |
| [system.md](system.md) | CLI, secrets, LaunchAgent, process model, status, logging, footprint |

## Conventions

- Requirements have stable IDs (`SCR-…`, `LFM-…`, `SYS-…`). Never reuse or renumber an ID;
  mark removed ones as *withdrawn*.
- **MUST** / **SHOULD** / **MAY** as in RFC 2119.
- Every requirement must be verifiable: by a unit test, an integration test, or a
  documented manual check.
- Statements are tagged when they rest on something not yet confirmed:
  - **[verified]**: observed on a real system (see main README).
  - **[assumed]**: believed true, must be confirmed; linked to an open question.
- `BIN` denotes the executable name: **`lastingfm`** (D-13), the same as the Cargo package and Homebrew formula.

## Scope

A headless macOS (user-level) daemon that observes Apple Music playback and
scrobbles music tracks to Last.fm, plus a small CLI to authenticate, install,
and inspect it.

### Non-goals (v1)

- Any GUI, menu bar item, notifications, or Dock presence.
- Players other than Apple Music (Spotify, browsers, etc.).
- Podcasts, radio, internet streams, audiobooks.
- Anti-cheat: skips and seeks count as listening.
- Recovering the in-progress play after a daemon crash.
- Love/unlove, tag editing, or any read-only Last.fm features.
- A configuration file. Revisit if an ignore list or tunable thresholds are wanted.
- Windows / Linux.

## Decision log

| ID | Decision | Rationale |
|----|----------|-----------|
| D-1 | Read playback from the `com.apple.Music.playerInfo` distributed notification. | Event-driven, no TCC permission. [verified] |
| D-2 | Pause **freezes** progress; resuming within **10 min** continues the same play; after that, a resume is a new play. | Tolerates short interruptions; a long pause counts as abandonment. One play scrobbles at most once. |
| D-3 | Scrobble threshold `min(50% of duration, 4 min)`; tracks of 30 s or less are never scrobbled. | Last.fm rules. |
| D-4 | Skips and seeks are listening. | Personal tracking tool; no policing. |
| D-5 | System sleep **cancels** the current play. | Sleeping is not listening. |
| D-6 | Repeat-one is detected by played time exceeding the duration, not by an event. | Works whether or not Music emits an event on loop. |
| D-7 | Only real music is scrobbled; streams/podcasts/radio are skipped. | Scope. |
| D-8 | Secrets (API key, secret, session key) live in the login Keychain, entered via `BIN auth`; no config file. | No plain-text secrets on disk; no UI needed. |
| D-9 | Keychain access goes through `/usr/bin/security`. | Keychain ACL then trusts a stable Apple binary, so `brew upgrade` / `cargo install` don't trigger access prompts for an unsigned, rebuilt binary. |
| D-10 | Two threads, blocking I/O, no async runtime; `ureq` with native TLS. | Minimal footprint. |
| D-11 | Distribution: `cargo install` and a Homebrew tap. | |
| D-12 | Losing the in-progress play on crash is acceptable. | Rare; low value. |
| D-13 | Executable, Cargo package and Homebrew formula are all `lastingfm`. | Cargo rejects `.` in names; one name everywhere is consistent. `lastingfm` was free on crates.io and in Homebrew (checked 2026-12-17). |

Note: the main README's "freeze on `Paused`/`Stopped`" predates D-2; this spec supersedes it.

## Open questions

Each must be resolved (and the spec amended) before the milestone that depends on it.

| ID | Question | How to resolve | Affects |
|----|----------|----------------|---------|
| Q-1 | Does Music emit a `playerInfo` event when a track loops (repeat-one) or is restarted from the beginning? | Event dump probe. | SCR-31 |
| Q-2 | Full `userInfo` key set: is there a `PersistentID`, `Album Artist`, a kind/media-type field? | Event dump probe. | SCR-2, SCR-10, LFM-21 |
| Q-3 | What do radio, internet streams, podcasts, and Apple Music 1-style stations look like in the notification? | Event dump probe. | SCR-11 |
| Q-4 | Does quitting (or a crash of) Music emit `Stopped`? | Probe; quit Music while playing. | SCR-51, SYS-45 |
| Q-5 | Does a headless process receive `NSWorkspaceWillSleepNotification` (no NSApplication)? | Probe; sleep the machine. | SYS-44, SCR-42 |
| Q-6 | Does Last.fm ignore an exact duplicate scrobble (same artist/track/timestamp)? | Manual test against the real API. | LFM-35 |
| Q-7 | Can secrets be written via `security add-generic-password` **without** appearing in argv (visible to `ps`)? Does reading via `security find-generic-password -w` avoid prompts across binary upgrades? | Probe. Fallback: `security-framework` crate (native API) and accept a re-approval prompt after upgrades. | SYS-10..13 |
| Q-8 | Last.fm API details (error codes, ignored-scrobble codes, max timestamp age, token/session lifetime) were written from memory; the docs were unreachable from the tooling. | Read the official docs (`last.fm/api`) and amend `lastfm.md`. | LFM-* |
| Q-9 | ~~Executable name~~ Resolved: see D-13. | — | — |
