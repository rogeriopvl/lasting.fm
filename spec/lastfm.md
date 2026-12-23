# Last.fm: auth, client, offline queue

> **Verification status:** checked against the official docs (Desktop How-To, Auth Spec,
> Scrobbling 2.0, and the `auth.getToken`, `auth.getSession`, `track.updateNowPlaying` and
> `track.scrobble` method pages) on 2026-12-17 (Q-8). Statements tagged **[docs]** come from
> them. The docs show XML only, so the JSON layout of responses is read leniently (LFM-33).

## 1. Protocol basics

- **LFM-1** API root: `https://ws.audioscrobbler.com/2.0/`. Responses are requested
  with `format=json`; errors come back as `{"error": <code>, "message": …}`. [verified
  against the live API with `auth.getToken`]
- **LFM-2** Write methods (`track.updateNowPlaying`, `track.scrobble`) and the auth
  methods are sent as HTTP `POST` with a UTF-8 form-encoded body, `method` included.
  [docs; verified live for `auth.getToken`] Whatever the HTTP status, the response body
  decides the outcome. [docs]
- **LFM-3** Every request MUST use HTTPS and SHOULD have a request timeout (connect plus
  read) of 15 s, so a dead network never blocks the worker indefinitely.
- **LFM-4** A `User-Agent` of `lasting.fm/<version>` is sent; it MUST NOT contain
  personal data.

### Signing

- **LFM-5** `api_sig` = lowercase hex `md5` of: all request parameters except `format`
  and `callback` (and `api_sig` itself), sorted by name in byte order, concatenated as
  `name` + `value` with no separators, followed by the shared secret. Strings are UTF-8.
  [docs]
- **LFM-6** Signing MUST be unit-tested, including non-ASCII values (e.g. `æ`) and indexed
  batch parameters (`artist[0]`, `artist[1]`, …; names are sorted in ASCII order, so
  `artist[10]` sorts before `artist[1]` and `artist[2]` [docs]).

## 2. Authentication (desktop flow)

Run by `BIN auth` (see SYS-20).

- **LFM-10** Steps [docs]:
  1. Prompt for API key and shared secret (secret input hidden).
  2. `auth.getToken` (signed) → `token`.
  3. Open `https://www.last.fm/api/auth/?api_key=<key>&token=<token>` in the default
     browser (`/usr/bin/open`); also print the URL.
  4. Wait for the user to press Enter after approving.
  5. `auth.getSession` with `token` (signed) → `session.key` and `session.name`.
  6. Store API key, secret, session key and username in the Keychain (SYS-10); show
     `Authenticated as <name>`.

  A token is valid for 60 minutes and can be used once [docs]. `auth.getSession` returns
  14 for a token not approved yet (retry step 5), 15 for an expired token and 4 for an
  invalid token (both: start again with `BIN auth`). [docs]
- **LFM-11** On failure at any step, nothing is written to the Keychain, and the error
  is shown in plain language (e.g. "token not approved yet, approve in the browser and
  press Enter again" lets the user retry step 5 without restarting).
- **LFM-12** Session keys do not expire; they become invalid only if the user revokes
  access in their Last.fm settings [docs]. The daemon only asks for re-auth when the API
  says so (LFM-41).

## 3. Now playing

- **LFM-20** On each `NowPlaying(track)` output, call `track.updateNowPlaying` with
  `artist`, `track`, `album`, `duration` (seconds, rounded down), `api_key`, `sk`,
  `api_sig`. [docs]
- **LFM-21** *Withdrawn:* Music provides no album artist (Q-2), so `albumArtist` is never
  sent.
- **LFM-22** Now-playing is **best effort**: sent once, never retried (as the docs
  require), never queued.
  Failures are logged at debug level. It is skipped while there are no credentials and
  while re-authentication is needed (LFM-41).

## 4. Scrobbling and the offline queue

Every scrobble goes through a persistent queue (write-ahead), even when online.

- **LFM-30** On each `Scrobble(track, timestamp)` output, the entry is **appended to the
  queue and persisted before** any network attempt. If the write fails, the entry stays in
  memory (error log) and is saved with the next successful write.
- **LFM-31** Queue file: `~/Library/Application Support/lasting.fm/queue.json` (JSON
  array; each entry: `artist`, `track`, `album`, `duration_secs`,
  `timestamp`). Writes are atomic: write a temp file in the same directory, `fsync`,
  `rename`.
- **LFM-32** Flushing sends entries oldest first in batches of **at most 50** via
  `track.scrobble` (indexed parameters `artist[i]`, `track[i]`, `timestamp[i]`,
  `album[i]`, `duration[i]`, with `0 <= i <= 49`). `timestamp` is when the track started,
  in UTC unix seconds. `chosenByUser` is not sent (it defaults to 1). [docs]
- **LFM-33** After a successful response, every entry of that batch is removed from the
  queue, **whether accepted or ignored**. Each ignored scrobble is logged at warn level
  with its reason. Ignored entries are never retried. Ignored codes [docs]: 1 artist
  filtered, 2 track filtered, 3 timestamp too old, 4 timestamp too new, 5 daily scrobble
  limit exceeded; more may be added, so unknown codes are logged as such. The JSON layout
  is read leniently (`scrobble` as one object or a list, `code` as a string or a number).
  Only an answer containing `scrobbles` counts as success; any other answer without an
  error is treated as transient, so entries are never removed without proof. If the
  results cannot be matched one-to-one to the batch, the answer is logged at warn level
  and every entry counts as accepted.
- **LFM-34** Flush triggers: right after an enqueue or a release (LFM-39) (even during a backoff, so a restored
  connection is noticed with the next track; such an attempt never pushes the backoff
  schedule later); at daemon start if the queue is not empty; on the retry timer
  (LFM-40).
- **LFM-35** A lost response can cause a retry of an already-recorded batch. v1 accepts
  this; Q-6 determines whether Last.fm itself drops exact duplicates.
- **LFM-36** *Withdrawn:* the docs give no age limit; Last.fm ignores entries that are too
  old (ignored code 3), which LFM-33 already handles.
- **LFM-37** Without credentials the daemon still queues scrobbles; it flushes once
  credentials become available (SYS-13).
- **LFM-38** A queue file that cannot be parsed is moved aside to
  `queue.json.corrupt-<unix time>` (never deleted), an error is logged, and the daemon
  starts with an empty queue. If the file cannot be read or moved aside, it is never
  written over: the queue lives in memory only until the daemon restarts (error log).
- **LFM-39** A new entry is saved at once (LFM-30) but **held**, not sent, until its play
  ends (SCR-23): next track, stop, quit, sleep, loop or pause expiry. Otherwise Last.fm
  lists the track as played while still showing it as playing, as if it were on its second
  play. Older entries are still sent and retried meanwhile, and a held entry causes no
  wake-ups. On a track change the new `updateNowPlaying` goes out before the held entry.
  Nothing is held across a restart: the start flush sends everything.

## 5. Errors and retry

Error classes:

| Class | Examples | Behaviour |
|-------|----------|-----------|
| Transient | network error, timeout, a response without a JSON body, API 8 (operation failed), 11 (service offline), 16 (temporarily unavailable), 29 (rate limit) | keep queue; retry with backoff |
| Auth | API 4 (auth failed), 9 (invalid session), 10 (invalid API key), 26 (suspended key) | keep queue; stop sending; mark `needs_auth` |
| Permanent request error | any other API error on a batch (e.g. 6 invalid parameters, 13 invalid signature) | see LFM-42 |

- **LFM-43** The docs name only 11 and 16 as retryable and only 9 as needing re-auth, and
  call every other code a malformed request [docs]. This spec deliberately treats 8 and 29
  as transient and 4, 10 and 26 as auth errors: they are not about one entry, and treating
  them as permanent would make LFM-42 drop the whole queue. The cost is that an entry that
  always gets 8 stalls the queue (with capped backoff) instead of being dropped.

- **LFM-40** Transient failures retry with exponential backoff: 30 s, doubling, capped
  at 1 h, reset after a success. The retry deadline is folded into the worker's single
  wait (SYS-41), so idle with an empty queue means no wake-ups.
- **LFM-41** On an auth error the daemon stops all API calls, records `needs_auth` in
  the status file (SYS-50), and logs an error naming `BIN auth`. It reloads credentials
  from the Keychain when signalled (SYS-13) and then resumes flushing.
- **LFM-42** A permanent error on a batch MUST NOT block the queue forever: retry the
  batch's entries one by one, and drop the ones that still fail with a permanent error
  (warn log with the entry) **only if at least one entry of the batch went through**. If
  every entry fails on its own, the problem is not with the entries (e.g. an API change):
  all are kept, an error is logged, and the flush backs off as for a transient error. A
  lone bad entry is therefore dropped once the next scrobble arrives and goes through. A
  signature error (13) is handled the same way, with an error log, since it can come from
  one entry's text but is most likely a bug.
