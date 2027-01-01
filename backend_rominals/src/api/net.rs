//! What the network code shares: one HTTP client, the limits on Finnhub and
//! Yahoo calls, pauses after a refusal, the last good answer of each kind,
//! answers that several threads want at once, and who a call is for.

use chrono::{DateTime, Utc};
use reqwest::blocking::Client;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

/// The client for every blocking request. It keeps connections open, which
/// saves a handshake on each call after the first to a site.
pub fn http() -> &'static Client {
    // HTTP/1 only: a request that times out then takes its connection with it.
    // With HTTP/2 every later request would go on using a connection that died
    // while the computer slept.
    static CLIENT: LazyLock<Client> = LazyLock::new(|| {
        Client::builder()
            .http1_only()
            .tcp_keepalive(Duration::from_secs(30))
            .build()
            .expect("the HTTP client starts")
    });
    &CLIENT
}

/// Locks even after a panic elsewhere: nothing here is left half-changed.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

static NEWEST_LOAD: AtomicU64 = AtomicU64::new(0);

/// One load of a ticker in the dashboard, by its request id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Load(u64);

impl Load {
    /// Makes this the newest load, so that work for older ones stops.
    pub fn start(id: u64) -> Self {
        NEWEST_LOAD.store(id, Ordering::Relaxed);
        Self(id)
    }

    pub fn is_newest(self) -> bool {
        NEWEST_LOAD.load(Ordering::Relaxed) == self.0
    }
}

/// Who waits for an answer. Decides who goes first when calls are short, and
/// whether the work is still worth doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    /// The ticker on screen, until another is loaded.
    Load(Load),
    /// Someone at the keyboard.
    User,
    /// Alerts and regular checks, which can wait.
    Background,
}

impl Purpose {
    pub fn is_wanted(self) -> bool {
        match self {
            Purpose::Load(load) => load.is_newest(),
            Purpose::User | Purpose::Background => true,
        }
    }
}

pub const SUPERSEDED: &str = "another ticker was loaded";

const MINUTE: Duration = Duration::from_secs(60);
const SECOND: Duration = Duration::from_secs(1);

/// Finnhub's free plan allows 60 calls a minute, and 30 a second on any plan.
/// A little is left for a second copy of Rominals.
pub static FINNHUB_CALLS: Limiter = Limiter::new(55, 25, 35);

/// Spreads calls out, so that none is refused.
pub struct Limiter {
    per_minute: usize,
    per_second: usize,
    /// What background work may use of a minute; the rest is for tickers.
    background: usize,
    calls: Mutex<Calls>,
}

struct Calls {
    /// The last minute's, oldest first.
    made: VecDeque<Instant>,
    paused_until: Option<Instant>,
}

impl Limiter {
    const fn new(per_minute: usize, per_second: usize, background: usize) -> Self {
        Self {
            per_minute,
            per_second,
            background,
            calls: Mutex::new(Calls {
                made: VecDeque::new(),
                paused_until: None,
            }),
        }
    }

    /// Counts a call, or says how long to wait before asking again.
    fn take(&self, purpose: Purpose, now: Instant) -> Result<(), Duration> {
        let mut calls = lock(&self.calls);
        if let Some(until) = calls.paused_until.filter(|until| *until > now) {
            return Err(until - now);
        }
        while calls
            .made
            .front()
            .is_some_and(|made| now.duration_since(*made) >= MINUTE)
        {
            calls.made.pop_front();
        }
        let per_minute = match purpose {
            Purpose::Background => self.background,
            Purpose::Load(_) | Purpose::User => self.per_minute,
        };
        for (limit, window) in [(per_minute, MINUTE), (self.per_second, SECOND)] {
            if let Some(index) = calls.made.len().checked_sub(limit) {
                let free_in = window.saturating_sub(now.duration_since(calls.made[index]));
                if !free_in.is_zero() {
                    return Err(free_in);
                }
            }
        }
        calls.made.push_back(now);
        Ok(())
    }

    /// Waits for a turn. False when the answer is no longer wanted.
    pub fn wait(&self, purpose: Purpose) -> bool {
        const LOOK_AGAIN: Duration = Duration::from_millis(100);
        while purpose.is_wanted() {
            match self.take(purpose, Instant::now()) {
                Ok(()) => return true,
                Err(wait) => thread::sleep(wait.min(LOOK_AGAIN)),
            }
        }
        false
    }

    /// Holds every call back, after the server has refused one.
    pub fn pause(&self, wait: Duration) {
        lock(&self.calls).paused_until = Some(Instant::now() + wait.min(MINUTE));
    }
}

/// How a server failed to answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// 429, with the wait it asked for, if any.
    TooMany(Option<Duration>),
    /// 5xx, with the same.
    Broken(Option<Duration>),
    /// No answer at all.
    Unreachable,
}

impl Refusal {
    /// The first pause and the longest one.
    fn pauses(self) -> (Duration, Duration) {
        match self {
            Self::TooMany(_) => (Duration::from_secs(2), Duration::from_secs(5 * 60)),
            Self::Broken(_) => (Duration::from_secs(1), Duration::from_secs(60)),
            // Short, so that prices come back soon after the network does.
            Self::Unreachable => (Duration::from_secs(1), Duration::from_secs(15)),
        }
    }

    fn asked(self) -> Option<Duration> {
        match self {
            Self::TooMany(wait) | Self::Broken(wait) => wait,
            Self::Unreachable => None,
        }
    }
}

/// `Retry-After`: a number of seconds or a date.
pub fn retry_after(header: &str, now: DateTime<Utc>) -> Option<Duration> {
    let header = header.trim();
    if let Ok(seconds) = header.parse() {
        return Some(Duration::from_secs(seconds));
    }
    let date = DateTime::parse_from_rfc2822(header).ok()?;
    // A date in the past means now.
    Some((date.to_utc() - now).to_std().unwrap_or_default())
}

/// A random number from 0 to 1. The standard library seeds each hasher anew.
pub fn random() -> f64 {
    use std::hash::{BuildHasher, Hasher, RandomState};
    let seed = RandomState::new().build_hasher().finish();
    seed as f64 / u64::MAX as f64
}

/// Whether a call may go out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Turn {
    Go,
    /// Too many calls lately. Ask again after this.
    Wait(Duration),
    /// The server is in trouble. No calls for this long.
    Closed(Duration),
}

/// A limit on calls that also stops them after a refusal: longer after each
/// one in a row, by a random part more, and at least as long as the server
/// asked for. Then a single call tests whether it works again. Every thread
/// goes through the same gate, and nothing here sleeps.
pub struct Gate {
    limiter: Limiter,
    trouble: Mutex<Trouble>,
}

#[derive(Default)]
struct Trouble {
    /// Refusals in a row.
    count: u32,
    last: Option<Instant>,
    until: Option<Instant>,
    /// When the call that tests the server went out.
    test: Option<Instant>,
}

/// A test call without a result after this long is given up.
const TEST_TIME: Duration = Duration::from_secs(12);
/// Nobody waits longer than this, whatever the server says.
const LONGEST_PAUSE: Duration = Duration::from_secs(60 * 60);

impl Gate {
    pub const fn new(per_minute: usize, per_second: usize, background: usize) -> Self {
        Self {
            limiter: Limiter::new(per_minute, per_second, background),
            trouble: Mutex::new(Trouble {
                count: 0,
                last: None,
                until: None,
                test: None,
            }),
        }
    }

    pub fn turn(&self, purpose: Purpose, now: Instant) -> Turn {
        const LOOK_AGAIN: Duration = Duration::from_millis(250);
        let mut trouble = lock(&self.trouble);
        if let Some(until) = trouble.until.filter(|until| *until > now) {
            return Turn::Closed(until - now);
        }
        let testing = |test: Instant| now.saturating_duration_since(test) < TEST_TIME;
        if trouble.count > 0 && trouble.test.is_some_and(testing) {
            return Turn::Closed(LOOK_AGAIN);
        }
        match self.limiter.take(purpose, now) {
            Ok(()) => {
                if trouble.count > 0 {
                    trouble.test = Some(now);
                }
                Turn::Go
            }
            Err(wait) => Turn::Wait(wait),
        }
    }

    /// `started` is when the call went out: one that left before the last
    /// refusal says nothing new.
    pub fn answered(&self, started: Instant) {
        let mut trouble = lock(&self.trouble);
        if trouble.last.is_none_or(|last| started >= last) {
            *trouble = Trouble::default();
        }
    }

    /// Pauses all calls. `random` is from 0 to 1.
    pub fn refused(&self, refusal: Refusal, started: Instant, now: Instant, random: f64) {
        let mut trouble = lock(&self.trouble);
        // Calls that were under way together count as one refusal, but the
        // longest wait asked for holds.
        if trouble.last.is_none_or(|last| started >= last) {
            trouble.count += 1;
            trouble.last = Some(now);
            trouble.test = None;
        }
        let (first, longest) = refusal.pauses();
        let doubled = first.saturating_mul(1 << (trouble.count - 1).min(16));
        let pause = doubled.min(longest);
        // Half of it is fixed, so that no pause is close to nothing.
        let mut wait = pause.mul_f64(0.5 + 0.5 * random);
        if let Some(asked) = refusal.asked() {
            wait = wait.max(asked.min(LONGEST_PAUSE) + first.mul_f64(random));
        }
        let until = now + wait.min(LONGEST_PAUSE);
        trouble.until = Some(trouble.until.map_or(until, |before| before.max(until)));
    }
}

/// The last good answer to each question, for when there is no new one.
pub struct LastGood<T> {
    most: usize,
    answers: Mutex<HashMap<String, (Instant, T)>>,
}

impl<T: Clone> LastGood<T> {
    pub fn new(most: usize) -> Self {
        Self {
            most,
            answers: Mutex::new(HashMap::new()),
        }
    }

    pub fn put(&self, key: &str, answer: T, now: Instant) {
        let mut answers = lock(&self.answers);
        answers.insert(key.to_string(), (now, answer));
        if answers.len() > self.most {
            let oldest = answers.iter().min_by_key(|(_, (at, _))| *at);
            if let Some(key) = oldest.map(|(key, _)| key.clone()) {
                answers.remove(&key);
            }
        }
    }

    /// The answer and its age.
    pub fn get(&self, key: &str, now: Instant) -> Option<(Duration, T)> {
        let answers = lock(&self.answers);
        let (at, answer) = answers.get(key)?;
        Some((now.saturating_duration_since(*at), answer.clone()))
    }
}

type Slot<T> = Arc<Mutex<Option<(Instant, T)>>>;

/// Answers kept for a short time. When several threads want the same one, the
/// first asks and the others wait for it.
pub struct Shared<T> {
    keep: Duration,
    slots: Mutex<HashMap<String, Slot<T>>>,
}

impl<T: Clone> Shared<T> {
    pub fn new(keep: Duration) -> Self {
        Self {
            keep,
            slots: Mutex::new(HashMap::new()),
        }
    }

    /// The saved answer to `key` while it is fresh, or what `ask` returns.
    /// Errors are not kept.
    pub fn get<E>(&self, key: &str, ask: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
        let fresh = |saved: &(Instant, T)| saved.0.elapsed() < self.keep;
        let slot = {
            let mut slots = lock(&self.slots);
            slots.retain(|_, slot| {
                let in_use = Arc::strong_count(slot) > 1;
                in_use || lock(slot).as_ref().is_some_and(fresh)
            });
            Arc::clone(slots.entry(key.to_string()).or_default())
        };
        let mut saved = lock(&slot);
        if let Some((_, answer)) = saved.as_ref().filter(|saved| fresh(saved)) {
            return Ok(answer.clone());
        }
        let answer = ask()?;
        *saved = Some((Instant::now(), answer.clone()));
        Ok(answer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn the_limiter_keeps_room_for_the_ticker_on_screen() {
        let limiter = Limiter::new(5, 100, 3);
        let start = Instant::now();
        for _ in 0..3 {
            assert!(limiter.take(Purpose::Background, start).is_ok());
        }
        assert_eq!(limiter.take(Purpose::Background, start), Err(MINUTE));
        let later = start + Duration::from_secs(20);
        assert!(limiter.take(Purpose::User, later).is_ok());
        assert!(limiter.take(Purpose::User, later).is_ok());
        assert_eq!(
            limiter.take(Purpose::User, later),
            Err(Duration::from_secs(40))
        );
        // The first three are a minute old by then.
        assert!(limiter.take(Purpose::User, start + MINUTE).is_ok());
    }

    #[test]
    fn the_limiter_spreads_bursts_and_stops_when_refused() {
        let limiter = Limiter::new(50, 2, 50);
        let start = Instant::now();
        assert!(limiter.take(Purpose::User, start).is_ok());
        assert!(limiter.take(Purpose::User, start).is_ok());
        assert_eq!(limiter.take(Purpose::User, start), Err(SECOND));
        assert!(limiter.take(Purpose::User, start + SECOND).is_ok());

        limiter.pause(Duration::from_secs(30));
        assert!(limiter.take(Purpose::User, start + 2 * SECOND).is_err());
        assert!(limiter.take(Purpose::User, start + MINUTE).is_ok());
    }

    #[test]
    fn an_answer_wanted_by_many_is_asked_for_once() {
        let shared = Shared::new(MINUTE);
        let asked = AtomicUsize::new(0);
        let get = |key: &str| {
            shared.get(key, || {
                asked.fetch_add(1, Ordering::SeqCst);
                thread::sleep(Duration::from_millis(30));
                Ok::<_, String>(key.len())
            })
        };
        thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| assert_eq!(get("SPY"), Ok(3)));
            }
        });
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        assert_eq!(get("NVDA"), Ok(4));
        assert_eq!(asked.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn failed_and_old_answers_are_asked_for_again() {
        let shared = Shared::new(Duration::ZERO);
        assert_eq!(shared.get("a", || Err::<i32, _>("no")), Err("no"));
        assert_eq!(shared.get("a", || Ok::<_, &str>(1)), Ok(1));
        assert_eq!(shared.get("a", || Ok::<_, &str>(2)), Ok(2));
    }

    const fn seconds(count: u64) -> Duration {
        Duration::from_secs(count)
    }

    #[test]
    fn each_refusal_in_a_row_doubles_the_pause_up_to_a_limit() {
        for (random, pauses) in [
            (1.0, [2, 4, 8, 16, 32, 64, 128, 256, 300, 300]),
            (0.0, [1, 2, 4, 8, 16, 32, 64, 128, 150, 150]),
        ] {
            let gate = Gate::new(1000, 100, 1000);
            let mut now = Instant::now();
            for pause in pauses {
                assert_eq!(gate.turn(Purpose::User, now), Turn::Go);
                gate.refused(Refusal::TooMany(None), now, now, random);
                assert_eq!(gate.turn(Purpose::User, now), Turn::Closed(seconds(pause)));
                now += seconds(pause);
            }
        }
    }

    #[test]
    fn a_wait_the_server_asks_for_is_kept() {
        let gate = Gate::new(1000, 100, 1000);
        let now = Instant::now();
        gate.refused(Refusal::TooMany(Some(seconds(90))), now, now, 0.0);
        // A shorter one from a call made at the same time doesn't cut it.
        gate.refused(Refusal::Unreachable, now - seconds(1), now, 0.0);
        assert_eq!(
            gate.turn(Purpose::User, now + seconds(89)),
            Turn::Closed(seconds(1))
        );
        assert_eq!(gate.turn(Purpose::User, now + seconds(90)), Turn::Go);

        let time = "2026-12-27T10:00:00Z".parse().unwrap();
        assert_eq!(retry_after(" 120 ", time), Some(seconds(120)));
        let date = |text| retry_after(text, time);
        assert_eq!(date("Sun, 27 Dec 2026 10:00:30 GMT"), Some(seconds(30)));
        assert_eq!(date("Sun, 27 Dec 2026 09:00:00 GMT"), Some(Duration::ZERO));
        assert_eq!(date("soon"), None);
    }

    #[test]
    fn one_call_tests_the_server_before_the_others_go() {
        let gate = Gate::new(1000, 100, 1000);
        let start = Instant::now();
        // Four calls that were under way together are one refusal.
        for _ in 0..4 {
            gate.refused(Refusal::Broken(None), start, start + seconds(1), 1.0);
        }
        let now = start + seconds(2);
        assert_eq!(gate.turn(Purpose::User, now), Turn::Go);
        assert!(matches!(gate.turn(Purpose::User, now), Turn::Closed(_)));
        // An answer to a call from before the refusal proves nothing.
        gate.answered(start);
        assert!(matches!(gate.turn(Purpose::User, now), Turn::Closed(_)));
        gate.answered(now);
        assert_eq!(gate.turn(Purpose::User, now), Turn::Go);
        assert_eq!(gate.turn(Purpose::User, now), Turn::Go);
    }

    #[test]
    fn random_stays_in_range_and_changes() {
        let values: Vec<f64> = (0..20).map(|_| random()).collect();
        assert!(values.iter().all(|value| (0.0..=1.0).contains(value)));
        assert!(values.iter().any(|value| *value != values[0]));
    }

    #[test]
    fn only_the_newest_answers_are_kept() {
        let saved = LastGood::new(2);
        let now = Instant::now();
        for (index, key) in ["a", "b", "c"].into_iter().enumerate() {
            saved.put(key, index, now + seconds(index as u64));
        }
        assert_eq!(saved.get("a", now), None);
        assert_eq!(saved.get("c", now + seconds(9)), Some((seconds(7), 2)));
    }
}
