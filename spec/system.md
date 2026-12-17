# System: CLI, secrets, LaunchAgent, process model, status, logging

## 1. Files and identifiers

| What | Value |
|------|-------|
| Executable | `BIN` = `lastingfm` (D-13) |
| Data dir | `~/Library/Application Support/lasting.fm/` (created with mode `0700`) |
| Queue | `<data dir>/queue.json` (LFM-31) |
| Status | `<data dir>/status.json` (SYS-50) |
| Lock | `<data dir>/daemon.lock` (SYS-42) |
| LaunchAgent label | `fm.lasting.agent` |
| LaunchAgent plist | `~/Library/LaunchAgents/fm.lasting.agent.plist` |
| Log | `~/Library/Logs/lasting.fm/lasting.fm.log` |
| Keychain service | `lasting.fm`; accounts `api_key`, `api_secret`, `session_key`, `username` |

## 2. Secrets

- **SYS-10** API key, shared secret, session key and username are stored as generic
  passwords in the user's login Keychain (service and accounts above). Nothing secret is
  ever written to disk outside the Keychain, printed, or logged.
- **SYS-11** Keychain reads and writes go through `/usr/bin/security` (D-9), so the item
  ACL trusts a stable Apple-signed binary and upgrades of `BIN` do not cause prompts.
  [verified, Q-7] Writes run `security -i` and send `add-generic-password -U …` lines on
  its stdin; reads run `find-generic-password -w` and take the value from its stdout.
- **SYS-12** Secrets MUST NOT be passed as command-line arguments (visible in `ps`). With
  `security -i` the process's argv is only `security -i` [verified, Q-7]. Because
  `security -i` tokenises its input line, stored values are limited to ASCII letters,
  digits, `.`, `_` and `-` (at most 256 bytes); anything else is rejected before writing.
  `security`'s own stderr is discarded, as it may echo the command line.
- **SYS-13** Credentials are read at daemon start. After `BIN auth` stores new
  credentials, it restarts the running agent (`launchctl kickstart -k
  gui/<uid>/fm.lasting.agent`) so they take effect; if the agent is not installed, it
  says so.

## 3. CLI

Hand-rolled or minimal argument parsing (no heavy CLI framework, SYS-62).

| Command | Behaviour |
|---------|-----------|
| `BIN run [-v] [--dump-events]` | Run the daemon in the foreground (SYS-40). `-v` = debug logging. `--dump-events` logs every `userInfo` key/value/type of each `playerInfo` notification (needed for Q-1..Q-4). |
| `BIN auth` | Interactive Last.fm login (LFM-10), then SYS-13. |
| `BIN install` | Write the LaunchAgent plist and load it (SYS-30). |
| `BIN uninstall [--purge]` | Unload and remove the plist. `--purge` also deletes the Keychain items and the data dir, after a y/N confirmation. |
| `BIN status` | Print status (SYS-51). |
| `BIN --version`, `BIN --help` | As usual. |

- **SYS-20** Exit codes: `0` success, `1` runtime error, `2` usage error. Errors go to
  stderr as one plain-language line.
- **SYS-21** All commands except `run` and `auth` are non-interactive (except the
  `--purge` confirmation).

## 4. LaunchAgent

- **SYS-30** `install` writes a plist with: `Label`; `ProgramArguments` = [absolute
  path to `BIN`, `run`]; `RunAtLoad` = true; `KeepAlive` = true; `ProcessType` =
  `Background`; `StandardOutPath` / `StandardErrorPath` = the log file. It then runs
  `launchctl bootstrap gui/<uid> <plist>`. It is idempotent: if already loaded, it boots
  out first and reloads.
- **SYS-31** `ProgramArguments` MUST NOT point into a version-specific Homebrew
  `Cellar` path. If the resolved executable is under `…/Cellar/…`, use
  `<brew prefix>/bin/BIN` instead.
- **SYS-32** `uninstall` runs `launchctl bootout gui/<uid>/fm.lasting.agent` (ignoring
  "not loaded") and removes the plist.

## 5. Process model

- **SYS-40** `run` uses exactly two long-lived threads:
  - **Main thread:** Cocoa run loop (`NSRunLoop::run`) [verified] hosting the
    observers (SYS-43..45, SYS-48). Observers only build `PlayerEvent`s (stamped per SCR-1) and
    send them over a `std::sync::mpsc` channel. No I/O on this thread.
    (Threads the system creates itself, such as idle libdispatch workers, don't count.)
  - **Worker thread:** owns the state machine, the Last.fm client, the queue and the
    status file.
- **SYS-41** Worker loop: block on `recv_timeout(earliest of state-machine deadline and
  retry deadline)`, or plain `recv()` when there is no deadline. Process due deadlines
  (SCR-43), then the event, then perform outputs. No polling, no periodic ticks.
- **SYS-42** Single instance: `run` takes an exclusive `flock` on the lock file; if the
  lock is held, it exits with code 1 and "already running". This prevents a manual `run`
  next to the agent from double-scrobbling.
- **SYS-43** Observe `com.apple.Music.playerInfo` on
  `NSDistributedNotificationCenter`. [verified]
- **SYS-44 (sleep)** Observe `NSWorkspaceWillSleepNotification` on
  `NSWorkspace.sharedWorkspace.notificationCenter` → `Sleep`. [verified]
- **SYS-45 (Music quit)** Observe `NSWorkspaceDidTerminateApplicationNotification`; if
  the bundle id is `com.apple.Music` → `MusicQuit`. A normal quit sends both `Stopped` and
  this notification [verified]; observing it also covers a crash without `Stopped`
  (untested).
- **SYS-46** On `SIGTERM` (launchd stop), the daemon exits promptly with code 0. The
  queue is already durable (LFM-30); the in-progress play is dropped (D-12).
- **SYS-47** A panic in the worker MUST terminate the process (non-zero), so launchd
  restarts it, instead of leaving a listener with a dead worker (`panic = "abort"`).
- **SYS-48 (wake)** Observe `NSWorkspaceDidWakeNotification` on the same centre as SYS-44
  → `Wake` (SCR-35). [verified]

## 6. Status

- **SYS-50** The worker writes `status.json` atomically whenever any of these change:
  `daemon_started_at`, `last_scrobble` (artist, track, timestamp), `last_error` (message,
  time), `needs_auth` (bool). Written on change only, never periodically.
- **SYS-51** `BIN status` prints, without network calls:
  - daemon: running / not running (lock held?), and installed / not installed (plist
    exists)
  - auth: `authenticated as <username>` / not authenticated / needs re-auth
    (`needs_auth`)
  - queue: number of pending scrobbles and the age of the oldest
  - last scrobble, and last error, if any

## 7. Logging

- **SYS-55** Logs go to stderr (launchd redirects them to the log file). Format:
  `<RFC 3339 local time> <LEVEL> <message>`.
- **SYS-56** Levels: `error`, `warn`, `info` (default), `debug` (`-v`). At `info`, at
  most one line per scrobble plus lifecycle and error lines, so the file grows by roughly
  100 bytes per track and needs no rotation in v1.
- **SYS-57** Logs MUST NOT contain secrets or signed request bodies.

## 8. Footprint and build (non-functional)

- **SYS-60** Idle (nothing playing, empty queue): 0 wake-ups from the daemon itself; CPU
  0%. Manual check: `top` / Activity Monitor "Idle Wake Ups".
- **SYS-61** Resident memory SHOULD stay under 10 MB; stripped release binary SHOULD
  be under 3 MB.
- **SYS-62** Dependencies are kept minimal and each must justify itself. Expected set:
  `objc2`, `objc2-foundation`, `objc2-app-kit`, `block2`, `ureq` (native TLS), `md5`,
  `serde` + `serde_json`, plus a hidden-input helper (e.g. `rpassword`). No async
  runtime, no `clap`.
- **SYS-63** Release profile: `lto = true`, `codegen-units = 1`, `panic = "abort"`,
  `strip = true`.
- **SYS-64** Targets: `aarch64-apple-darwin` and `x86_64-apple-darwin`. Minimum macOS
  version: to be decided (developed and tested on macOS 27).
