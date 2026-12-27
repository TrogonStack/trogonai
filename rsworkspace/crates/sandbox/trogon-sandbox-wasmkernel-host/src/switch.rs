use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Wake, Waker};
use std::thread::{self, Thread};

/// Tells the thread that drives one run to kill it.
#[derive(Debug, Default)]
pub(crate) struct Switch(AtomicBool);

impl Switch {
    /// `driver` parks between looks at the switch.
    pub(crate) fn turn(&self, driver: &Thread) {
        self.0.store(true, Ordering::Release);
        driver.unpark();
    }

    pub(crate) fn is_turned(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

struct Unpark(Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

/// A waker that ends this thread's next `park`.
pub(crate) fn unpark_this_thread() -> Waker {
    Waker::from(Arc::new(Unpark(thread::current())))
}
