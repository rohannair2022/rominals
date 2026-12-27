//! What the network code shares: one HTTP client, the limit on Finnhub calls,
//! answers that several threads want at once, and who a call is for.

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
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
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
}
