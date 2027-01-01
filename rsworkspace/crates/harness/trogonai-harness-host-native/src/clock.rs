//! The machine's own clocks.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Once, PoisonError};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant, SystemTime};

use trogonai_harness_host::{Clock, Timer};

/// Wall-clock time from the operating system, and monotonic time from a start
/// this clock remembers.
///
/// [`Clock::elapsed`] uses a monotonic clock so elapsed durations cannot move backward.
#[derive(Debug, Clone)]
pub struct SystemClock {
    started: Instant,
}

impl SystemClock {
    /// A clock whose monotonic zero is now.
    #[must_use]
    pub fn new() -> Self {
        Self {
            started: Instant::now(),
        }
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for SystemClock {
    fn now(&self) -> SystemTime {
        SystemTime::now()
    }

    fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }
}

/// A timer whose sleeps are woken by a thread of its own.
///
/// A sleep registers its deadline with one shared timer thread and returns
/// `Pending`; that thread waits for the earliest deadline it holds and wakes the
/// sleeper once it passes. Nothing occupies the polling thread meanwhile, so a
/// sleep raced against another future leaves the executor free to collect
/// that future's answer, and a sleep dropped before it fires is forgotten.
#[derive(Debug, Clone, Copy, Default)]
pub struct BlockingTimer;

#[async_trait::async_trait]
impl Timer for BlockingTimer {
    async fn sleep(&self, duration: Duration) {
        let Some(deadline) = Instant::now().checked_add(duration) else {
            return std::future::pending().await;
        };
        Sleep { deadline, alarm: None }.await;
    }
}

/// One sleep until `deadline`.
struct Sleep {
    deadline: Instant,
    alarm: Option<(u64, Arc<Alarm>)>,
}

impl Future for Sleep {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if Instant::now() >= self.deadline {
            return Poll::Ready(());
        }
        if let Some((_, alarm)) = &self.alarm {
            return alarm.poll(cx.waker());
        }
        let alarm = Arc::new(Alarm(Mutex::new(Some(cx.waker().clone()))));
        let key = alarms().set(self.deadline, Arc::clone(&alarm));
        self.alarm = Some((key, alarm));
        Poll::Pending
    }
}

impl Drop for Sleep {
    fn drop(&mut self) {
        if let Some((key, _)) = self.alarm.take() {
            alarms().forget(self.deadline, key);
        }
    }
}

/// Who to wake when a sleep's deadline passes; `None` once it has.
struct Alarm(Mutex<Option<Waker>>);

impl Alarm {
    fn poll(&self, waker: &Waker) -> Poll<()> {
        let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match &mut *held {
            None => Poll::Ready(()),
            Some(held) => {
                held.clone_from(waker);
                Poll::Pending
            }
        }
    }

    fn ring(&self) {
        let waker = self.0.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

/// Every pending sleep, by deadline, and the thread that rings them.
struct Alarms {
    pending: Mutex<Pending>,
    changed: Condvar,
}

struct Pending {
    next_key: u64,
    by_deadline: BTreeMap<(Instant, u64), Arc<Alarm>>,
}

static ALARMS: Alarms = Alarms {
    pending: Mutex::new(Pending {
        next_key: 0,
        by_deadline: BTreeMap::new(),
    }),
    changed: Condvar::new(),
};

#[expect(
    clippy::expect_used,
    reason = "without its timer thread no deadline in the process can fire"
)]
fn alarms() -> &'static Alarms {
    static RINGER: Once = Once::new();
    RINGER.call_once(|| {
        std::thread::Builder::new()
            .name("timer".to_owned())
            .spawn(|| ALARMS.ring_forever())
            .expect("the timer thread starts");
    });
    &ALARMS
}

impl Alarms {
    fn lock(&self) -> MutexGuard<'_, Pending> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set(&self, deadline: Instant, alarm: Arc<Alarm>) -> u64 {
        let mut pending = self.lock();
        let key = pending.next_key;
        pending.next_key += 1;
        pending.by_deadline.insert((deadline, key), alarm);
        let earliest = pending
            .by_deadline
            .first_key_value()
            .is_some_and(|(first, _)| *first == (deadline, key));
        drop(pending);
        if earliest {
            self.changed.notify_one();
        }
        key
    }

    fn forget(&self, deadline: Instant, key: u64) {
        self.lock().by_deadline.remove(&(deadline, key));
    }

    fn ring_forever(&self) {
        let mut pending = self.lock();
        loop {
            let now = Instant::now();
            let later = pending.by_deadline.split_off(&(now, u64::MAX));
            let due = std::mem::replace(&mut pending.by_deadline, later);
            if !due.is_empty() {
                drop(pending);
                due.values().for_each(|alarm| alarm.ring());
                pending = self.lock();
                continue;
            }
            pending = match pending.by_deadline.first_key_value() {
                Some(((deadline, _), _)) => {
                    let wait = deadline.saturating_duration_since(now);
                    self.changed
                        .wait_timeout(pending, wait)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0
                }
                None => self.changed.wait(pending).unwrap_or_else(PoisonError::into_inner),
            };
        }
    }
}

#[cfg(test)]
mod tests;
