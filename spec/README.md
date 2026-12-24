# lasting.fm — Specification

This folder is the **source of truth for behaviour**. Code and tests follow the
spec; if they disagree, either the code is wrong or the spec gets amended first.

| File | Covers |
|------|--------|
| [README.md](README.md) | Scope, conventions, decision log, open questions |
| [scrobbling.md](scrobbling.md) | Input events, track eligibility, the scrobble state machine (pure core) |
| [lastfm.md](lastfm.md) | Last.fm auth, signing, now-playing, scrobbling, offline queue |
| [system.md](system.md) | CLI, secrets, LaunchAgent, process model, status, logging, footprint |
| [plan.md](plan.md) | Milestones the project was built in, each with its "done when" checks |

## Conventions

- Requirements have stable IDs (`SCR-…`, `LFM-…`, `SYS-…`). Never reuse or renumber an ID;
  mark removed ones as *withdrawn*.
- **MUST** / **SHOULD** / **MAY** as in RFC 2119.
- Every requirement must be verifiable: by a unit test, an integration test, or a
  documented manual check.
- Statements are tagged when they rest on something not yet confirmed:
  - **[verified]**: observed on a real system (probe results in [scrobbling.md](scrobbling.md)).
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
| D-11 | Distribution: a Homebrew tap only, for now (the formula lives only in [rogeriopvl/homebrew-tap](https://github.com/rogeriopvl/homebrew-tap)). The formula has no `service` block; `BIN install` owns the LaunchAgent. | `cargo install` dropped by the owner (2026-12-17). A `brew services` plist would run a second daemon next to ours. |
| D-12 | Losing the in-progress play on crash is acceptable. | Rare; low value. |
| D-13 | Executable, Cargo package and Homebrew formula are all `lastingfm`. | Cargo rejects `.` in names; one name everywhere is consistent. `lastingfm` was free on crates.io and in Homebrew (checked 2026-12-17). |
| D-14 | Track identity is `artist` + `name` + `album`; duration is excluded and updated in place. | Music corrects `Total Time` during a play; including it would drop the play and lose the scrobble. [verified] |
| D-15 | System wake **also** cancels the current play. | Music sends `Playing` + `Paused` just after the sleep notification, leaving a stale play that could resume with a pre-sleep timestamp. |

## Open questions

Each must be resolved (and the spec amended) before the milestone that depends on it.

| ID | Question | How to resolve | Affects |
|----|----------|----------------|---------|
| Q-1 | ~~Event on repeat-one loop or restart?~~ Resolved: neither sends an event (SCR-31). | — | — |
| Q-2 | ~~Full `userInfo` key set?~~ Resolved: `Album`, `Artist`, `Genre`, `Name`, `Player State`, `Total Time`, sometimes `Composer`; no persistent ID, album artist or media kind (SCR-2, SCR-5, LFM-21). | — | — |
| Q-3 | ~~Radio, streams, podcasts?~~ Resolved: SCR-10 excludes live radio; podcasts never reach Music; internet streams and artist stations untested (SCR-11). | — | — |
| Q-4 | ~~Does quitting Music emit `Stopped`?~~ Resolved: quit sends `Stopped` and the termination notification; a crash is untested (SCR-51, SYS-45). | — | — |
| Q-5 | ~~Sleep notification delivered to a headless process?~~ Resolved: yes; Music then sends `Playing` + `Paused` (SYS-44, SCR-35, D-15). | — | — |
| Q-6 | Does Last.fm ignore an exact duplicate scrobble (same artist/track/timestamp)? | Manual test against the real API. | LFM-35 |
| Q-7 | ~~Secrets via `security` without argv exposure, no prompts after upgrades?~~ Resolved: `security -i` takes the commands on stdin; reads via `find-generic-password -w` do not prompt, since `security` itself created the items (SYS-11, SYS-12). | — | — |
| Q-8 | ~~Last.fm API details?~~ Resolved: checked against the official docs, pasted in by hand because the site refuses automated fetches; see the status note in `lastfm.md`. The JSON response layout is checked live in M4. | — | — |
| Q-9 | ~~Executable name~~ Resolved: see D-13. | — | — |
