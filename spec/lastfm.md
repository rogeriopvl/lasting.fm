# Last.fm: auth, client, offline queue

> **Verification status:** the Last.fm API docs could not be fetched while writing this
> file. Protocol details below come from prior knowledge and are tagged **[assumed, Q-8]**
> until checked against `https://www.last.fm/api`.

## 1. Protocol basics

- **LFM-1** API root: `https://ws.audioscrobbler.com/2.0/`. Responses are requested
  with `format=json`; errors come back as `{"error": <code>, "message": …}`. [verified
  against the live API with `auth.getToken`]
- **LFM-2** Write methods (`track.updateNowPlaying`, `track.scrobble`) and the auth
  methods are sent as HTTP `POST` with a form-encoded body. [verified for `auth.getToken`;
  the rest assumed, Q-8]
- **LFM-3** Every request MUST use HTTPS and SHOULD have a request timeout (connect plus
  read) of 15 s, so a dead network never blocks the worker indefinitely.
- **LFM-4** A `User-Agent` of `lasting.fm/<version>` is sent; it MUST NOT contain
  personal data.

### Signing

- **LFM-5** `api_sig` = lowercase hex `md5` of: all request parameters except `format`
  and `callback` (and `api_sig` itself), sorted by name in byte order, concatenated as
  `name` + `value` with no separators, followed by the shared secret. Strings are UTF-8.
  [assumed, Q-8]
- **LFM-6** Signing MUST be unit-tested, including non-ASCII values (e.g. `æ`) and indexed
  batch parameters (`artist[0]`, `artist[1]`, …; sorting is plain string sorting, so
  `artist[10]` sorts before `artist[2]`).

## 2. Authentication (desktop flow)

Run by `BIN auth` (see SYS-20).

- **LFM-10** Steps [assumed, Q-8]:
  1. Prompt for API key and shared secret (secret input hidden).
  2. `auth.getToken` (signed) → `token`.
  3. Open `https://www.last.fm/api/auth/?api_key=<key>&token=<token>` in the default
     browser (`/usr/bin/open`); also print the URL.
  4. Wait for the user to press Enter after approving.
  5. `auth.getSession` with `token` (signed) → `session.key` and `session.name`.
  6. Store API key, secret and session key in the Keychain (SYS-10); show
     `Authenticated as <name>`.
- **LFM-11** On failure at any step, nothing is written to the Keychain, and the error
  is shown in plain language (e.g. "token not approved yet, approve in the browser and
  press Enter again" lets the user retry step 5 without restarting).
- **LFM-12** Session keys are treated as long-lived; the daemon only re-auths when the
  API says the session is invalid (LFM-41).

## 3. Now playing

- **LFM-20** On each `NowPlaying(track)` output, call `track.updateNowPlaying` with
  `artist`, `track`, `album`, `duration` (seconds, rounded down), `api_key`, `sk`,
  `api_sig`.
- **LFM-21** *Withdrawn:* Music provides no album artist (Q-2), so `albumArtist` is never
  sent.
- **LFM-22** Now-playing is **best effort**: sent once, never retried, never queued.
  Failures are logged at debug level. It is skipped while there are no credentials.

## 4. Scrobbling and the offline queue

Every scrobble goes through a persistent queue (write-ahead), even when online.

- **LFM-30** On each `Scrobble(track, timestamp)` output, the entry is **appended to the
  queue and persisted before** any network attempt.
- **LFM-31** Queue file: `~/Library/Application Support/lasting.fm/queue.json` (JSON
  array; each entry: `artist`, `track`, `album`, `duration_secs`,
  `timestamp`). Writes are atomic: write a temp file in the same directory, `fsync`,
  `rename`.
- **LFM-32** Flushing sends entries oldest first in batches of **at most 50** via
  `track.scrobble` (indexed parameters `artist[i]`, `track[i]`, `timestamp[i]`,
  `album[i]`, `duration[i]`). [assumed, Q-8]
- **LFM-33** After a successful response, every entry of that batch is removed from the
  queue, **whether accepted or ignored**. Each ignored scrobble is logged at warn level
  with its reason. Ignored entries are never retried.
- **LFM-34** Flush triggers: right after an enqueue; at daemon start if the queue is not
  empty; on the retry timer (LFM-40).
- **LFM-35** A lost response can cause a retry of an already-recorded batch. v1 accepts
  this; Q-6 determines whether Last.fm itself drops exact duplicates.
- **LFM-36** Entries older than Last.fm's acceptance window (believed to be 14 days)
  MUST be dropped at flush time with a warn log. [assumed, Q-8]
- **LFM-37** Without credentials the daemon still queues scrobbles; it flushes once
  credentials become available (SYS-13).

## 5. Errors and retry

Error classes (codes [assumed, Q-8]):

| Class | Examples | Behaviour |
|-------|----------|-----------|
| Transient | network error, timeout, HTTP 5xx, API 11 (service offline), 16 (temporarily unavailable), 29 (rate limit) | keep queue; retry with backoff |
| Auth | API 4 (auth failed), 9 (invalid session), 10 (invalid API key), 26 (suspended key) | keep queue; stop sending; mark `needs_auth` |
| Permanent request error | other API errors on a batch (e.g. 6 invalid parameters, 13 invalid signature) | see LFM-42 |

- **LFM-40** Transient failures retry with exponential backoff: 30 s, doubling, capped
  at 1 h, reset after a success. The retry deadline is folded into the worker's single
  wait (SYS-41), so idle with an empty queue means no wake-ups.
- **LFM-41** On an auth error the daemon stops all API calls, records `needs_auth` in
  the status file (SYS-50), and logs an error naming `BIN auth`. It reloads credentials
  from the Keychain when signalled (SYS-13) and then resumes flushing.
- **LFM-42** A permanent error on a batch MUST NOT block the queue forever: retry the
  batch's entries one by one, drop the ones that still fail with a permanent error (warn
  log with the entry), and keep the rest. A signature error (13) is treated as a bug: log
  an error and keep the entries.
