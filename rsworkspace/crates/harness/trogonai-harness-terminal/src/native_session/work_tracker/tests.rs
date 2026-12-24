use std::cell::RefCell;

use super::*;

/// Also used, via its `pub(crate)` visibility here, by other files'
/// tests (e.g. `supported_registry`'s `start` tests) that need to
/// assert on live-work updates rather than merely stub them out.
#[derive(Default)]
pub(crate) struct RecordingTracker {
    pub(crate) live_calls: RefCell<Vec<bool>>,
}

impl WorkTracker for RecordingTracker {
    fn update(&self, live: bool) {
        self.live_calls.borrow_mut().push(live);
    }
}

#[test]
fn update_reports_live_work() {
    let tracker = RecordingTracker::default();
    tracker.update(true);
    tracker.update(false);
    assert_eq!(vec![true, false], *tracker.live_calls.borrow());
}

/// Also used, via its `pub(crate)` visibility here, by other files'
/// tests that need a tracker fixture with nothing to assert on.
pub(crate) struct SilentTracker;

impl WorkTracker for SilentTracker {
    fn update(&self, _live: bool) {}
}
