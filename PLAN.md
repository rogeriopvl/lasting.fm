# Plan

Milestones in order. Each one names the spec requirements it implements and is done
only when its checks pass. Behaviour is defined in [spec/](spec/README.md); this
file only sequences the work.

## M0 — Skeleton and event dump (resolves Q-1..Q-5)

- `cargo init` (package and binary `lastingfm`, D-13), release profile (SYS-63).
- Main-thread run loop with the `playerInfo` observer (SYS-43), plus sleep (SYS-44) and
  Music-quit (SYS-45) observers; `run --dump-events` logs all keys, values and types.
- Run the probes: repeat-one/restart (Q-1), full key set (Q-2), streams/radio/podcasts
  (Q-3), quitting Music (Q-4), sleep delivery (Q-5).
- **Done when:** the answers are recorded in `spec/README.md` and the affected
  requirements amended.

## M1 — State machine (SCR-*)

- Pure core: `TrackInfo`, eligibility, identity, play model, transitions, deadlines.
- **Done when:** every scenario T-1..T-24 is a passing unit test; no macOS imports in the
  module.

## M2 — Daemon wiring (SYS-40..47)

- Listener → channel → worker loop with `recv_timeout`; lock file; SIGTERM; logging
  (SYS-55..57). Outputs only logged at this point.
- **Done when:** running `run -v` and playing music shows correct now-playing/scrobble
  decisions in the log; sleeping and waking the Mac logs `Sleep` and `Wake` (SYS-48);
  idle shows no wake-ups (SYS-60).

## M3 — Secrets and auth (SYS-10..13, LFM-1..12; resolves Q-7, Q-8)

- Check the Last.fm docs and amend `lastfm.md` (Q-8). Run the `security` probe (Q-7).
- Signing with unit tests (LFM-5, LFM-6); `BIN auth` end to end.
- **Done when:** `auth` stores credentials, survives a rebuild without Keychain prompts,
  and no secret appears in `ps`, logs or files.

## M4 — Now playing, scrobbling, queue (LFM-20..42)

- Client calls, write-ahead queue, batching, error classes, backoff, permanent-error
  isolation.
- Manually check duplicate handling (Q-6).
- **Done when:** scrobbles appear on Last.fm; with Wi-Fi off they queue and flush on
  reconnect within the backoff window; queue logic covered by unit tests with a fake
  client.

## M5 — Install, status, distribution (SYS-20..32, SYS-50..51, SYS-61, SYS-64)

- `install` / `uninstall [--purge]`, `status`, Homebrew Cellar path rule.
- Homebrew tap formula (D-11: Homebrew only; `cargo install` dropped).
- **Done when:** fresh install → login → reboot → scrobbles without any manual step;
  `status` is accurate; footprint targets measured and recorded.
