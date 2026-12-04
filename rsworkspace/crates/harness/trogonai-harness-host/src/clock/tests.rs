use std::sync::{Arc, Mutex};

use super::*;

#[derive(Debug, Default)]
struct SteppedClock {
    offset: Arc<Mutex<Duration>>,
}

impl Clock for SteppedClock {
    fn now(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH + *self.offset.lock().expect("clock poisoned")
    }

    fn elapsed(&self) -> Duration {
        *self.offset.lock().expect("clock poisoned")
    }
}

impl SteppedClock {
    fn advance(&self, by: Duration) {
        *self.offset.lock().expect("clock poisoned") += by;
    }
}

#[test]
fn the_date_comes_from_the_clock_rather_than_from_anywhere_else() {
    let clock = SteppedClock::default();
    assert_eq!(today_utc(&clock).to_string(), "1970-01-01");
    clock.advance(Duration::from_secs(86_400 * 20_000));
    assert_eq!(today_utc(&clock).to_string(), "2024-10-04");
}
