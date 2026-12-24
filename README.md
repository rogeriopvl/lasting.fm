# lasting.fm

A tiny, headless Last.fm scrobbler for **Apple Music** on macOS.

## Why

The official Last.fm desktop app for the Mac is still built for Intel processors
only. On Apple Silicon Macs it runs through Rosetta 2, and Apple has announced that
macOS 27 is the last release with full Rosetta support: from macOS 28, only a
limited subset remains, for older games. Unless Last.fm ships a native version, the
official app will stop working.

The other scrobblers out there do a lot more (charts, stats, support for many
players), and that comes at a cost in memory and CPU for something that sits in the
background all day.

lasting.fm does one thing: it makes sure the tracks you play in Apple Music are
scrobbled to Last.fm, with the smallest memory and CPU footprint it can. No window,
no Dock icon, no menu bar item, and nothing at all happening when nothing is
playing.

## Features

- **Event-driven:** reacts to Apple Music's own notifications, no polling. Idle means
  0% CPU and no wake-ups.
- **Small:** one ~1 MB binary, about 2–6 MB of memory.
- **Reliable:** every scrobble is saved to disk before it is sent. Offline or Last.fm
  down? Scrobbles wait in a queue and go out when the connection is back.
- **No extra permissions:** no Automation or Accessibility prompts.
- **Private:** credentials live in the macOS Keychain; nothing is sent anywhere but
  Last.fm.

## Requirements

- macOS with the Music app (developed and tested on macOS 27, Apple Silicon)
- A Last.fm account, and your own **Last.fm API key and shared secret**: create
  them at <https://www.last.fm/api/account/create> (Last.fm may require a Pro
  subscription for this)

## Installation

### Homebrew

```sh
brew install rogeriopvl/tap/lastingfm
```

### From source

With a Rust toolchain ([rustup](https://rustup.rs)):

```sh
git clone https://github.com/rogeriopvl/lasting.fm.git
cd lasting.fm
cargo build --release
# the binary is target/release/lastingfm
```

## Getting started

```sh
lastingfm auth      # log in to Last.fm, once
lastingfm install   # start in the background, now and at every login
lastingfm status    # check that it is working
```

`auth` asks for your API key and secret, opens Last.fm in your browser to approve
access, and stores everything in the Keychain. Then play something in Apple Music:
it shows up as *now playing* on your profile. Once you have played half of it (or 4
minutes), it counts as a scrobble, which appears on your profile when the track ends.

> Running another scrobbler (such as the official Last.fm app) at the same time will
> scrobble every track twice. Quit it and remove it from your login items.

## Usage

| Command | What it does |
|---|---|
| `lastingfm auth` | Log in to Last.fm and store the credentials in the Keychain |
| `lastingfm install` | Install and start the background agent (also at login) |
| `lastingfm status` | Show whether it runs, the account, the queue, the last scrobble and the last error |
| `lastingfm uninstall` | Stop and remove the background agent |
| `lastingfm uninstall --purge` | Also delete the credentials, the queue and the logs (asks first) |
| `lastingfm run [-v]` | Run in the foreground, e.g. to watch what it does (`-v` for debug logs) |

Example:

```text
$ lastingfm status
daemon:        running, agent installed
auth:          authenticated as rj
queue:         empty
last scrobble: Djevel - Afgrundsferd (played 2026-12-18 13:22)
```

After upgrading with Homebrew, run `lastingfm install` again so the background agent
restarts with the new version. Don't use `brew services` with lastingfm: `install`
manages its own agent.

## When does a track scrobble?

lasting.fm follows Last.fm's rules:

- The track must be **longer than 30 seconds**.
- It scrobbles once you have listened to **half of it, or 4 minutes**, whichever
  comes first. Only time actually played counts; seeking ahead doesn't.
- The scrobble's time is when you **started** the track.

And a few rules of its own:

- **Pausing** keeps the play going for up to 10 minutes; resume later and it counts
  as a new play.
- **Repeat one** scrobbles every time round.
- **Sleeping the Mac** ends the current play, so a track left playing overnight
  doesn't scrobble in the morning.
- **Radio stations** and other items without artist or duration information are
  skipped.

## How it works

Apple Music announces every play, pause, stop and track change to the system.
lasting.fm listens for those announcements and keeps track of how long each track
has really been playing. When a track reaches the scrobble point, it is saved to a
queue on disk, and sent to Last.fm when the track ends. (Sent earlier, your profile
would show it as played and still playing, as if you were on your second listen.) Until
then, `lastingfm status` counts it as waiting.

If Last.fm can't be reached, lasting.fm tries again later, waiting from 30 seconds
up to an hour between attempts. Anything played while offline is sent once the
connection is back.

### Files

| What | Where |
|---|---|
| Credentials | macOS Keychain, service `lasting.fm` |
| Queue and status | `~/Library/Application Support/lasting.fm/` |
| Log | `~/Library/Logs/lasting.fm/lasting.fm.log` |
| Background agent | `~/Library/LaunchAgents/fm.lasting.agent.plist` |

## Troubleshooting

- **Nothing is scrobbled:** run `lastingfm status`. If it says *needs re-auth*, run
  `lastingfm auth` again. For details, look at the log, or stop the agent and run
  `lastingfm run -v` to watch events as they arrive.
- **Every track appears twice:** another scrobbler is running; see above.
- **"already running":** only one lastingfm runs at a time. The background agent is
  probably up already, which is what you want.

## Development

```sh
cargo test                                    # unit tests
cargo clippy --all-targets -- -D warnings     # lints
cargo run -- run -v                           # run in the foreground with debug logs
```

The behaviour is specified in [`spec/`](spec/README.md): scrobbling rules, the Last.fm
integration and the system side, each requirement with an ID referenced from the code
and tests. Read it before changing behaviour, and update it with the change.

### Releasing

1. Set the version in `Cargo.toml` (and `Cargo.lock`), and merge to `main` with green CI.
2. Tag that commit `v<version>`, push the tag, and draft the GitHub release.
3. In [homebrew-tap](https://github.com/rogeriopvl/homebrew-tap), open a PR that updates
   `url` and `sha256` in `Formula/lastingfm.rb`. Once its CI is green, run the
   `brew pr-pull` workflow with the PR number and head commit (don't use the merge
   button: the workflow publishes the bottle and lands the PR).
4. Check `brew install rogeriopvl/tap/lastingfm`, then publish the release.

Contributions are welcome: please open an issue to discuss larger changes first.

## License

[MIT](LICENSE)

---

lasting.fm is not affiliated with Last.fm or Apple.
