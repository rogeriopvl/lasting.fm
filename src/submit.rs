//! Sending to Last.fm: now-playing, the scrobble queue, error classes and backoff
//! (spec/lastfm.md §3–5).

use crate::clock;
use crate::lastfm::{self, Error, MAX_BATCH, Outcome};
use crate::queue::{Entry, Queue};
use crate::scrobble::{Mono, Track};
use crate::status::{LastError, LastScrobble, Status, StatusFile};
use crate::{debug, error, info, warn};

/// LFM-40
const BACKOFF_START_MS: u64 = 30_000;
const BACKOFF_CAP_MS: u64 = 3_600_000;

/// The calls the submitter needs; a fake implements it in tests.
pub trait Api {
    fn update_now_playing(&self, track: &Track) -> Result<(), Error>;
    fn scrobble(&self, batch: &[Entry]) -> Result<Vec<Outcome>, Error>;
}

impl Api for lastfm::Client {
    fn update_now_playing(&self, track: &Track) -> Result<(), Error> {
        lastfm::Client::update_now_playing(self, track)
    }
    fn scrobble(&self, batch: &[Entry]) -> Result<Vec<Outcome>, Error> {
        lastfm::Client::scrobble(self, batch)
    }
}

/// lastfm.md §5, with the deviations of LFM-43.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    Transient,
    Auth,
    /// 13: our signature is wrong, which is a bug, never the entry's fault (LFM-42).
    Signature,
    Permanent,
}

fn classify(e: &Error) -> Class {
    match e {
        Error::Transport(_) => Class::Transient,
        Error::Api { code, .. } => match code {
            8 | 11 | 16 | 29 => Class::Transient,
            4 | 9 | 10 | 26 => Class::Auth,
            13 => Class::Signature,
            _ => Class::Permanent,
        },
    }
}

pub struct Submitter<A: Api> {
    queue: Queue,
    api: Option<A>,
    needs_auth: bool,
    /// Next backoff delay, and when the next retry is due (LFM-40).
    backoff_ms: u64,
    retry_at: Option<Mono>,
    /// The current flush was triggered by a new scrobble (LFM-34): a failure then keeps
    /// any running backoff schedule instead of extending it.
    enqueue_flush: bool,
    /// The newest entry belongs to the play still in progress: saved, but not sent until
    /// `release` (LFM-39).
    holding: bool,
    status: StatusFile,
}

impl<A: Api> Submitter<A> {
    pub fn new(queue: Queue, api: Option<A>, status: StatusFile) -> Self {
        Submitter {
            status,
            queue,
            api,
            needs_auth: false,
            backoff_ms: BACKOFF_START_MS,
            retry_at: None,
            enqueue_flush: false,
            holding: false,
        }
    }

    /// LFM-20, LFM-22: best effort; never retried or queued.
    pub fn now_playing(&self, track: &Track) {
        let Some(api) = self.api.as_ref().filter(|_| !self.needs_auth) else {
            return;
        };
        if let Err(e) = api.update_now_playing(track) {
            debug!("now playing not sent: {e}");
        }
    }

    /// LFM-30: persisted at once, but held until its play ends (LFM-39). Everything queued
    /// before it is flushed (LFM-34), including an entry held until now.
    pub fn enqueue(&mut self, entry: Entry, now: Mono) {
        if let Err(e) = self.queue.push(entry) {
            // Kept in memory; the next successful write saves it too.
            error!("cannot save the scrobble queue: {e}");
        }
        self.holding = true;
        self.flush_new(now);
    }

    /// LFM-39: the play of the held entry, if any, has ended; sends it.
    pub fn release(&mut self, now: Mono) {
        if std::mem::take(&mut self.holding) {
            self.flush_new(now);
        }
    }

    fn flush_new(&mut self, now: Mono) {
        self.enqueue_flush = true;
        self.flush(now);
        self.enqueue_flush = false;
    }

    /// How many entries, from the front, may be sent now: all but a held one.
    fn sendable(&self) -> usize {
        self.queue.entries().len() - usize::from(self.holding)
    }

    /// When the worker must wake up to retry, if ever (SYS-41).
    pub fn retry_deadline(&self) -> Option<Mono> {
        if self.can_send() && self.sendable() > 0 {
            self.retry_at
        } else {
            None
        }
    }

    /// Called when the worker's wait times out: retries if the backoff has elapsed.
    pub fn on_timer(&mut self, now: Mono) {
        if self.retry_at.is_some_and(|at| at <= now) {
            self.flush(now);
        }
    }

    fn can_send(&self) -> bool {
        self.api.is_some() && !self.needs_auth
    }

    /// Sends queued entries oldest first, in batches of at most 50, until none but a
    /// held one is left or a call fails.
    pub fn flush(&mut self, now: Mono) {
        if !self.can_send() {
            return;
        }
        while self.sendable() > 0 {
            let n = self.sendable().min(MAX_BATCH);
            match self.send(0, n) {
                Ok(outcomes) => {
                    for (i, outcome) in outcomes.iter().enumerate() {
                        self.report(i, outcome);
                    }
                    let newest = outcomes
                        .iter()
                        .rposition(|o| *o == Outcome::Accepted)
                        .map(|i| self.queue.entries()[i].clone());
                    if let Some(entry) = newest {
                        self.record_scrobble(&entry);
                    }
                    // LFM-33: the whole batch leaves the queue, in one write.
                    if let Err(e) = self.queue.remove_front(n) {
                        error!("cannot save the scrobble queue: {e}");
                    }
                    self.succeeded();
                }
                Err(e) => match classify(&e) {
                    Class::Permanent | Class::Signature => {
                        warn!("batch of {n} rejected ({e}); sending its scrobbles one by one");
                        if !self.isolate(n, now) {
                            return;
                        }
                        self.succeeded();
                    }
                    class => return self.failed(class, &e, now),
                },
            }
        }
    }

    fn send(&self, start: usize, n: usize) -> Result<Vec<Outcome>, Error> {
        let api = self.api.as_ref().expect("can_send checked");
        api.scrobble(&self.queue.entries()[start..start + n])
    }

    /// LFM-33: the entry at `index` leaves the queue, accepted or ignored.
    fn accept(&mut self, index: usize, outcome: &Outcome) {
        self.report(index, outcome);
        if *outcome == Outcome::Accepted {
            let entry = self.queue.entries()[index].clone();
            self.record_scrobble(&entry);
        }
        if let Err(e) = self.queue.remove(index) {
            error!("cannot save the scrobble queue: {e}");
        }
    }

    fn report(&self, index: usize, outcome: &Outcome) {
        let entry = &self.queue.entries()[index];
        match outcome {
            Outcome::Accepted => debug!("scrobbled: {} - {}", entry.artist, entry.track),
            Outcome::Ignored { code, message } => warn!(
                "Last.fm ignored {} - {} @ {}: {} ({message})",
                entry.artist,
                entry.track,
                entry.timestamp,
                ignored_reason(*code)
            ),
        }
    }

    /// LFM-42: after a permanent error on a batch, send its first `n` entries one by one.
    /// Entries that fail permanently again are dropped, but only if another entry of the
    /// batch went through: if none did, the error is not about the entries, and all are
    /// kept. Returns `false` if it stopped with the queue not flushed (already handled).
    fn isolate(&mut self, n: usize, now: Mono) -> bool {
        // Entries that failed alone stay at the front, in order, until the end.
        let mut rejected: Vec<String> = Vec::new();
        let mut sent = 0;
        for _ in 0..n {
            let index = rejected.len();
            match self.send(index, 1) {
                Ok(outcomes) => {
                    if let Some(outcome) = outcomes.first() {
                        self.accept(index, outcome);
                    }
                    sent += 1;
                }
                Err(e) => match classify(&e) {
                    Class::Permanent | Class::Signature => {
                        if classify(&e) == Class::Signature {
                            error!("Last.fm rejected the request signature: {e}");
                        }
                        rejected.push(e.to_string());
                    }
                    class => {
                        self.failed(class, &e, now);
                        return false;
                    }
                },
            }
        }
        if sent == 0 {
            error!(
                "Last.fm rejected each of {n} scrobble(s) on its own; keeping them, as the \
                 problem is not with one scrobble"
            );
            self.record(|s| {
                s.last_error = Some(LastError {
                    message: format!("Last.fm rejected each of {n} queued scrobble(s)"),
                    time: clock::wall_now() / 1000,
                })
            });
            self.back_off(now);
            return false;
        }
        for reason in &rejected {
            let entry = &self.queue.entries()[0];
            let message = format!(
                "dropped scrobble {} - {} @ {}: {reason}",
                entry.artist, entry.track, entry.timestamp
            );
            warn!("{message}");
            self.record(|s| {
                s.last_error = Some(LastError {
                    message,
                    time: clock::wall_now() / 1000,
                })
            });
            if let Err(e) = self.queue.remove(0) {
                error!("cannot save the scrobble queue: {e}");
            }
        }
        true
    }

    fn succeeded(&mut self) {
        self.backoff_ms = BACKOFF_START_MS;
        self.retry_at = None;
    }

    fn failed(&mut self, class: Class, e: &Error, now: Mono) {
        let error = LastError {
            message: e.to_string(),
            time: clock::wall_now() / 1000,
        };
        let auth = class == Class::Auth;
        self.record(|s| {
            s.last_error = Some(error);
            s.needs_auth |= auth;
        });
        if auth {
            // LFM-41: stop all calls until re-authenticated (the agent restarts).
            self.needs_auth = true;
            self.retry_at = None;
            error!("Last.fm rejected the credentials ({e}); run `lastingfm auth`");
            return;
        }
        info!(
            "sending failed ({e}); {} scrobble(s) queued",
            self.queue.entries().len()
        );
        self.back_off(now);
    }

    fn record_scrobble(&mut self, entry: &Entry) {
        let last = LastScrobble {
            artist: entry.artist.clone(),
            track: entry.track.clone(),
            timestamp: entry.timestamp,
        };
        self.record(|s| s.last_scrobble = Some(last));
    }

    /// SYS-50: status is best effort; a failed write is only logged.
    fn record(&mut self, change: impl FnOnce(&mut Status)) {
        if let Err(e) = self.status.update(change) {
            error!("cannot save the status file: {e}");
        }
    }

    /// LFM-40. A flush triggered by a new scrobble keeps a running schedule (LFM-34).
    fn back_off(&mut self, now: Mono) {
        if self.enqueue_flush && self.retry_at.is_some() {
            return;
        }
        debug!("retrying in {} s", self.backoff_ms / 1000);
        self.retry_at = Some(now + self.backoff_ms);
        self.backoff_ms = (self.backoff_ms * 2).min(BACKOFF_CAP_MS);
    }
}

/// LFM-33: the ignored codes from the docs; new ones are shown as numbers.
fn ignored_reason(code: i64) -> String {
    match code {
        1 => "artist filtered".into(),
        2 => "track filtered".into(),
        3 => "timestamp too old".into(),
        4 => "timestamp too new".into(),
        5 => "daily scrobble limit exceeded".into(),
        other => format!("ignored code {other}"),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::path::PathBuf;

    use super::*;
    use crate::queue::tests::{entry, temp_dir};

    /// Answers scrobble calls from a script and records what it was sent. Unscripted
    /// calls accept everything.
    struct Fake {
        replies: RefCell<VecDeque<Result<Vec<Outcome>, Error>>>,
        calls: RefCell<Vec<Vec<Entry>>>,
        now_playing: RefCell<usize>,
        /// The queue file, to check it was written before the call (LFM-30).
        queue_file: PathBuf,
        on_disk_at_call: RefCell<Vec<Vec<Entry>>>,
    }

    impl Api for &Fake {
        fn update_now_playing(&self, _: &Track) -> Result<(), Error> {
            *self.now_playing.borrow_mut() += 1;
            Err(Error::Transport("offline".into()))
        }
        fn scrobble(&self, batch: &[Entry]) -> Result<Vec<Outcome>, Error> {
            self.calls.borrow_mut().push(batch.to_vec());
            let on_disk = std::fs::read(&self.queue_file).unwrap();
            self.on_disk_at_call
                .borrow_mut()
                .push(serde_json::from_slice(&on_disk).unwrap());
            self.replies
                .borrow_mut()
                .pop_front()
                .unwrap_or_else(|| Ok(vec![Outcome::Accepted; batch.len()]))
        }
    }

    fn api_err(code: i64) -> Result<Vec<Outcome>, Error> {
        Err(Error::Api {
            code,
            message: format!("error {code}"),
        })
    }

    fn offline() -> Result<Vec<Outcome>, Error> {
        Err(Error::Transport("offline".into()))
    }

    impl<A: Api> Submitter<A> {
        /// A scrobble whose play ends right away.
        fn enqueue_ended(&mut self, entry: Entry, now: Mono) {
            self.enqueue(entry, now);
            self.release(now);
        }
    }

    struct Setup {
        fake: Fake,
        path: PathBuf,
    }

    impl Setup {
        fn new(name: &str, replies: Vec<Result<Vec<Outcome>, Error>>) -> Self {
            let path = temp_dir(name).join("queue.json");
            Setup {
                fake: Fake {
                    replies: RefCell::new(replies.into()),
                    calls: RefCell::new(Vec::new()),
                    now_playing: RefCell::new(0),
                    queue_file: path.clone(),
                    on_disk_at_call: RefCell::new(Vec::new()),
                },
                path,
            }
        }
        fn submitter(&self) -> Submitter<&Fake> {
            Submitter::new(
                Queue::load(self.path.clone()).0,
                Some(&self.fake),
                self.status_file(),
            )
        }
        fn status_file(&self) -> StatusFile {
            StatusFile::start(self.path.with_file_name("status.json"), 1).0
        }
        fn status(&self) -> Status {
            Status::read(&self.path.with_file_name("status.json"))
                .unwrap()
                .unwrap()
        }
        fn batch_sizes(&self) -> Vec<usize> {
            self.fake.calls.borrow().iter().map(Vec::len).collect()
        }
        fn on_disk(&self) -> Vec<Entry> {
            Queue::load(self.path.clone()).0.entries().to_vec()
        }
    }

    #[test]
    fn enqueue_persists_before_sending_then_empties_the_queue() {
        let s = Setup::new("wal", vec![]);
        let mut sub = s.submitter();
        sub.enqueue_ended(entry(1), 0);
        assert_eq!(*s.fake.on_disk_at_call.borrow(), vec![vec![entry(1)]]);
        assert!(s.on_disk().is_empty());
        assert_eq!(sub.retry_deadline(), None);
    }

    #[test]
    fn scrobble_is_saved_but_held_until_released() {
        let s = Setup::new("held", vec![]);
        let mut sub = s.submitter();
        sub.enqueue(entry(1), 0);
        sub.flush(1);
        assert!(s.batch_sizes().is_empty());
        assert_eq!(s.on_disk(), vec![entry(1)]);
        assert_eq!(sub.retry_deadline(), None, "no wake-ups for a held entry");
        sub.release(2);
        assert_eq!(sent(&s), vec![vec![1]]);
        assert!(s.on_disk().is_empty());
        sub.release(3);
        assert_eq!(s.batch_sizes(), vec![1], "nothing left to release");
    }

    #[test]
    fn backlog_is_sent_while_the_newest_is_held() {
        let s = Setup::new("held-backlog", vec![offline(), offline()]);
        let mut sub = s.submitter();
        sub.enqueue_ended(entry(1), 0);
        sub.enqueue(entry(2), 10_000);
        assert_eq!(sub.retry_deadline(), Some(30_000));
        sub.on_timer(30_000);
        assert_eq!(sent(&s), vec![vec![1], vec![1], vec![1]]);
        assert_eq!(s.on_disk(), vec![entry(2)]);
        assert_eq!(sub.retry_deadline(), None);
    }

    #[test]
    fn isolation_leaves_the_held_entry_alone() {
        let s = Setup::new(
            "held-isolate",
            vec![
                offline(),
                api_err(6),
                api_err(6),
                Ok(vec![Outcome::Accepted]),
            ],
        );
        let mut sub = queued(&s, 2);
        sub.enqueue(entry(3), 1);
        assert_eq!(sent(&s), vec![vec![1], vec![1, 2], vec![1], vec![2]]);
        assert_eq!(s.on_disk(), vec![entry(3)]);
    }

    #[test]
    fn a_new_scrobble_releases_the_one_held_before() {
        let s = Setup::new("held-next", vec![]);
        let mut sub = s.submitter();
        sub.enqueue(entry(1), 0);
        sub.enqueue(entry(2), 1);
        assert_eq!(sent(&s), vec![vec![1]]);
        assert_eq!(s.on_disk(), vec![entry(2)]);
    }

    #[test]
    fn held_scrobble_is_sent_after_a_restart() {
        let s = Setup::new("held-restart", vec![]);
        s.submitter().enqueue(entry(1), 0);
        s.submitter().flush(0);
        assert_eq!(sent(&s), vec![vec![1]]);
    }

    #[test]
    fn status_records_last_scrobble_error_and_needs_auth() {
        let s = Setup::new("status", vec![offline(), api_err(9)]);
        let mut sub = queued(&s, 2);
        let st = s.status();
        assert!(st.last_error.unwrap().message.contains("offline"));
        assert_eq!(st.last_scrobble, None);
        sub.flush(1);
        assert!(s.status().needs_auth);
        // A new run with working credentials sends the queue; the newest is recorded.
        let mut sub = s.submitter();
        assert!(!s.status().needs_auth);
        sub.flush(2);
        let last = s.status().last_scrobble.unwrap();
        assert_eq!(last.timestamp, entry(2).timestamp);
    }

    #[test]
    fn ignored_scrobbles_leave_the_queue() {
        let ignored = Outcome::Ignored {
            code: 1,
            message: "filtered".into(),
        };
        let s = Setup::new("ignored", vec![Ok(vec![ignored])]);
        let mut sub = s.submitter();
        sub.enqueue_ended(entry(1), 0);
        assert!(s.on_disk().is_empty());
        assert_eq!(s.status().last_scrobble, None, "ignored is not scrobbled");
    }

    #[test]
    fn isolation_records_the_newest_accepted_and_the_drop() {
        let s = Setup::new(
            "status-isolate",
            vec![
                offline(),
                api_err(6),
                Ok(vec![Outcome::Accepted]),
                api_err(6),
            ],
        );
        let mut sub = queued(&s, 2);
        sub.flush(1);
        let st = s.status();
        assert_eq!(st.last_scrobble.unwrap().timestamp, entry(1).timestamp);
        assert!(
            st.last_error
                .unwrap()
                .message
                .starts_with("dropped scrobble")
        );
    }

    #[test]
    fn flushes_oldest_first_in_batches_of_fifty() {
        let s = Setup::new("batches", vec![offline()]);
        let mut sub = s.submitter();
        sub.enqueue_ended(entry(0), 0); // fails: queue kept
        for n in 1..120 {
            sub.queue.push(entry(n)).unwrap();
        }
        sub.flush(0);
        assert_eq!(s.batch_sizes(), vec![1, 50, 50, 20]);
        let calls = s.fake.calls.borrow();
        assert_eq!(calls[1][0], entry(0));
        assert_eq!(calls[3][19], entry(119));
        assert!(s.on_disk().is_empty());
    }

    #[test]
    fn existing_queue_is_flushed_on_start() {
        let s = Setup::new("start", vec![]);
        {
            let (mut q, _) = Queue::load(s.path.clone());
            q.push(entry(1)).unwrap();
            q.push(entry(2)).unwrap();
        }
        let mut sub = s.submitter();
        sub.flush(0);
        assert_eq!(s.batch_sizes(), vec![2]);
        assert!(s.on_disk().is_empty());
    }

    #[test]
    fn transient_errors_back_off_exponentially_and_reset_on_success() {
        let s = Setup::new(
            "backoff",
            vec![offline(), api_err(16), api_err(29), api_err(8), api_err(11)],
        );
        let mut sub = s.submitter();
        sub.enqueue_ended(entry(1), 0);
        assert_eq!(sub.retry_deadline(), Some(30_000));
        sub.on_timer(29_999);
        assert_eq!(s.batch_sizes().len(), 1, "not due yet");
        sub.on_timer(30_000);
        assert_eq!(sub.retry_deadline(), Some(90_000));
        sub.on_timer(90_000);
        assert_eq!(sub.retry_deadline(), Some(210_000));
        sub.on_timer(210_000);
        assert_eq!(sub.retry_deadline(), Some(450_000));
        sub.on_timer(450_000);
        assert_eq!(sub.retry_deadline(), Some(450_000 + 480_000));
        assert_eq!(s.on_disk(), vec![entry(1)]);
        // The next attempt succeeds: queue empty, backoff reset.
        sub.on_timer(930_000);
        assert!(s.on_disk().is_empty());
        assert_eq!(sub.retry_deadline(), None);
        assert_eq!(sub.backoff_ms, BACKOFF_START_MS);
    }

    #[test]
    fn backoff_is_capped_at_one_hour() {
        let s = Setup::new("cap", (0..10).map(|_| offline()).collect());
        let mut sub = s.submitter();
        sub.enqueue_ended(entry(1), 0);
        let mut now = 0;
        for _ in 0..9 {
            now = sub.retry_deadline().unwrap();
            sub.on_timer(now);
        }
        assert_eq!(sub.retry_deadline(), Some(now + BACKOFF_CAP_MS));
    }

    #[test]
    fn auth_errors_stop_all_sending_and_keep_the_queue() {
        for code in [4, 9, 10, 26] {
            let s = Setup::new(&format!("auth{code}"), vec![api_err(code)]);
            let mut sub = s.submitter();
            sub.enqueue_ended(entry(1), 0);
            sub.enqueue_ended(entry(2), 1);
            sub.flush(2);
            sub.now_playing(&Track {
                name: "n".into(),
                artist: "a".into(),
                album: "b".into(),
                duration_ms: 100_000,
            });
            assert_eq!(s.batch_sizes(), vec![1], "code {code}");
            assert_eq!(*s.fake.now_playing.borrow(), 0);
            assert_eq!(sub.retry_deadline(), None);
            assert_eq!(s.on_disk(), vec![entry(1), entry(2)]);
        }
    }

    /// Queue entries 1..=n with the first send failing (so nothing is sent yet).
    fn queued(s: &Setup, n: u64) -> Submitter<&Fake> {
        let mut sub = s.submitter();
        sub.enqueue_ended(entry(1), 0);
        for i in 2..=n {
            sub.queue.push(entry(i)).unwrap();
        }
        sub
    }

    fn sent(s: &Setup) -> Vec<Vec<u64>> {
        s.fake
            .calls
            .borrow()
            .iter()
            .map(|b| b.iter().map(|e| e.timestamp - 1_797_000_000).collect())
            .collect()
    }

    #[test]
    fn permanent_batch_error_drops_only_the_bad_entry() {
        let s = Setup::new(
            "isolate",
            vec![
                offline(),
                api_err(6),
                Ok(vec![Outcome::Accepted]),
                api_err(6),
                Ok(vec![Outcome::Accepted]),
            ],
        );
        let mut sub = queued(&s, 3);
        sub.flush(1);
        assert_eq!(
            sent(&s),
            vec![vec![1], vec![1, 2, 3], vec![1], vec![2], vec![3]]
        );
        assert!(s.on_disk().is_empty());
        assert_eq!(sub.retry_deadline(), None);
    }

    #[test]
    fn bad_entry_in_front_is_dropped_once_another_goes_through() {
        let s = Setup::new(
            "isolate-front",
            vec![
                offline(),
                api_err(6),
                api_err(6),
                Ok(vec![Outcome::Accepted]),
            ],
        );
        let mut sub = queued(&s, 2);
        sub.flush(1);
        assert_eq!(sent(&s), vec![vec![1], vec![1, 2], vec![1], vec![2]]);
        assert!(s.on_disk().is_empty());
    }

    #[test]
    fn errors_on_every_entry_keep_the_whole_queue() {
        // A request-wide problem (e.g. an API change) must not wipe the queue.
        let s = Setup::new(
            "isolate-systemic",
            vec![offline(), api_err(6), api_err(6), api_err(6), api_err(6)],
        );
        let mut sub = queued(&s, 3);
        sub.flush(1);
        assert_eq!(s.on_disk(), vec![entry(1), entry(2), entry(3)]);
        assert_eq!(sub.retry_deadline(), Some(1 + 60_000));
    }

    #[test]
    fn transient_error_while_isolating_keeps_the_rest() {
        let s = Setup::new(
            "isolate-transient",
            vec![
                offline(),
                api_err(6),
                Ok(vec![Outcome::Accepted]),
                offline(),
            ],
        );
        let mut sub = queued(&s, 3);
        sub.flush(1);
        // entry 1 went through; entry 2 hit a network error: 2 and 3 stay.
        assert_eq!(s.on_disk(), vec![entry(2), entry(3)]);
        assert!(sub.retry_deadline().is_some());
    }

    #[test]
    fn signature_error_on_one_entry_does_not_stall_the_queue() {
        let s = Setup::new(
            "signature",
            vec![
                offline(),
                api_err(13),
                api_err(13),
                Ok(vec![Outcome::Accepted]),
            ],
        );
        let mut sub = queued(&s, 2);
        sub.flush(1);
        assert!(s.on_disk().is_empty());
    }

    #[test]
    fn signature_error_on_a_lone_entry_keeps_it() {
        let s = Setup::new("signature-lone", vec![api_err(13), api_err(13)]);
        let mut sub = s.submitter();
        sub.enqueue_ended(entry(1), 0);
        assert_eq!(s.on_disk(), vec![entry(1)]);
        assert_eq!(sub.retry_deadline(), Some(30_000));
    }

    #[test]
    fn new_scrobbles_during_backoff_do_not_extend_it() {
        let s = Setup::new("enqueue-backoff", (0..5).map(|_| offline()).collect());
        let mut sub = s.submitter();
        sub.enqueue_ended(entry(1), 0);
        assert_eq!(sub.retry_deadline(), Some(30_000));
        sub.enqueue_ended(entry(2), 10_000); // tried, failed, schedule kept
        sub.enqueue_ended(entry(3), 20_000);
        // Each new scrobble tries the backlog, then everything once its play ends.
        assert_eq!(s.batch_sizes(), vec![1, 1, 2, 2, 3]);
        assert_eq!(sub.retry_deadline(), Some(30_000));
        // The timer retry then succeeds (unscripted call).
        sub.on_timer(30_000);
        assert!(s.on_disk().is_empty());
    }

    #[test]
    fn without_credentials_scrobbles_are_only_queued() {
        let path = temp_dir("nocreds").join("queue.json");
        let status = StatusFile::start(path.with_file_name("status.json"), 1).0;
        let mut sub: Submitter<&Fake> = Submitter::new(Queue::load(path.clone()).0, None, status);
        sub.enqueue_ended(entry(1), 0);
        assert_eq!(sub.retry_deadline(), None);
        assert_eq!(Queue::load(path).0.entries(), &[entry(1)]);
    }

    #[test]
    fn now_playing_failure_is_not_retried() {
        let s = Setup::new("np", vec![]);
        let sub = s.submitter();
        let t = Track {
            name: "n".into(),
            artist: "a".into(),
            album: "b".into(),
            duration_ms: 100_000,
        };
        sub.now_playing(&t);
        assert_eq!(*s.fake.now_playing.borrow(), 1);
        assert_eq!(sub.retry_deadline(), None);
        assert!(s.fake.calls.borrow().is_empty());
    }
}
