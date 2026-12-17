# lasting.fm

A minimal, headless macOS background daemon that scrobbles tracks played in
**Apple Music** to **Last.fm**. No UI, no app bundle, near-zero idle CPU.

Status: working (M0–M5 of [PLAN.md](PLAN.md)). Repo is local only (no remote yet).

## Install

With Homebrew, from a tap holding [packaging/homebrew/lastingfm.rb](packaging/homebrew/lastingfm.rb):

```sh
brew install --HEAD <user>/tap/lastingfm
lastingfm auth      # once: log in to Last.fm (needs your own API key and secret)
lastingfm install   # run in the background, now and at every login
lastingfm status    # check it
```

`lastingfm uninstall` removes the background agent; `--purge` also removes the
credentials, the queue and the logs. From a checkout, `cargo build --release` and run
`target/release/lastingfm install` instead.

The behaviour spec in [spec/](spec/README.md) is the source of truth; where it differs
from this README, the spec wins. Work order: [PLAN.md](PLAN.md).

## Goals

- Single small binary, written in **Rust**.
- Event-driven (no polling): idle = 0% CPU.
- Runs at login via a user LaunchAgent; no Dock icon, no menu bar item.
- Reliable: never lose a scrobble (offline queue + retry), never double-scrobble.

## How we read what Apple Music is playing (verified)

Apple Music posts the distributed notification **`com.apple.Music.playerInfo`**
on every play / pause / stop / track change. Observed via
`NSDistributedNotificationCenter` — **no Automation/TCC permission needed**.

Verified on macOS 27.3 (Dec 2026) with throwaway probes in both Rust
(`objc2` + `objc2-foundation` + `block2`) and Go (cgo + inline Obj-C). Both
received every event. Rust was chosen: pure Rust, no cgo, smaller/leaner binary.

Fields confirmed in `userInfo` (7 keys observed per event; dump all keys early on to
see the full set, e.g. whether a `PersistentID` is present):

| Key            | Example                       |
|----------------|-------------------------------|
| `Name`         | `Naa Skrider Natten Sort`     |
| `Artist`       | `Djevel`                      |
| `Album`        | `Naa skrider natten sort`     |
| `Player State` | `Playing` / `Paused` / `Stopped` |
| `Total Time`   | `662000` (milliseconds)       |

UTF-8 (e.g. `æ`) comes through fine.

### Observed behaviour / quirks

- Pause then resume emits a second `Playing` event for the **same** track —
  must not be treated as a new play.
- The notification has **no playback position**. Listened time must be tracked
  locally: accumulate wall-clock time while `Playing`, freeze on `Paused`/`Stopped`.
- Requires a running Cocoa run loop on the main thread (`NSRunLoop::run`).

### Rejected alternatives

- **AppleScript / ScriptingBridge polling** — works, gives player position, but
  needs Automation permission and polling. Keep only as a fallback if a field is
  missing from the notification.
- **MediaRemote private framework** — entitlement-gated since macOS 15.4. Not viable.

### Minimal Rust observer (from the probe)

```toml
objc2 = "0.6"
objc2-foundation = { version = "0.3", features = ["NSDistributedNotificationCenter","NSNotification","NSRunLoop","NSString","NSDictionary","NSOperation","block2"] }
block2 = "0.6"
```

```rust
let center = NSDistributedNotificationCenter::defaultCenter();
let name = NSString::from_str("com.apple.Music.playerInfo");
let block = RcBlock::new(|n: NonNull<NSNotification>| {
    let info = unsafe { n.as_ref() }.userInfo(); // NSDictionary<NSString, AnyObject>
    // extract Name / Artist / Album / Player State / Total Time
});
let _obs = unsafe { center.addObserverForName_object_queue_usingBlock(Some(&name), None, None, &block) };
NSRunLoop::currentRunLoop().run();
```

Note: `{:?}` on the dictionary only prints object pointers — read values via
`objectForKey` and convert `NSString` / `NSNumber` explicitly.

## Last.fm scrobbling rules

- Track must be **longer than 30 s**.
- Scrobble once played for **half its duration or 4 minutes**, whichever is first.
- Send `track.updateNowPlaying` when a track starts playing.
- `track.scrobble` accepts batches of up to **50**; timestamp = when playback started (UTC unix).
- API calls are signed: `api_sig = md5(sorted key+value pairs concatenated + secret)`.
- Auth: API key + shared secret (from a Last.fm API account) → one-time
  desktop/mobile auth flow → long-lived **session key**.

## Planned architecture

1. **Listener** — `com.apple.Music.playerInfo` observer on the main run loop; turns
   notifications into typed `PlayerEvent`s and sends them over a channel.
2. **Scrobble state machine** — pure, unit-testable logic (no macOS deps): current
   track identity, accumulated play time, threshold check, dedupe of pause/resume,
   "scrobbled already" flag per play.
3. **Last.fm client** — signing, `updateNowPlaying`, batched `scrobble`
   (e.g. `ureq`/`reqwest` + `md5`).
4. **Offline queue** — persist failed scrobbles (JSON in
   `~/Library/Application Support/lasting.fm/`), retry with backoff / on next success.
5. **Secrets** — session key (and API secret) stored in the macOS Keychain.
6. **CLI** (one binary, subcommands):
   - `lasting.fm run` — the daemon
   - `lasting.fm auth` — one-time Last.fm login, stores session key
   - `lasting.fm install` / `uninstall` — write/remove the LaunchAgent plist
     (`~/Library/LaunchAgents/`, `RunAtLoad` + `KeepAlive`)
7. **Logging** — unified log (`os_log`) or stderr captured by launchd.

## Suggested first steps

1. `cargo init`; port the probe and **log every key** in the notification `userInfo`.
2. Implement and unit-test the scrobble state machine.
3. Last.fm auth + client, then wire everything together.
4. Offline queue, LaunchAgent install, polish.
