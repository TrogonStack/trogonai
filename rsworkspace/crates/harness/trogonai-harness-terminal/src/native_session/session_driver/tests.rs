use std::cell::RefCell;

use super::*;

/// Records every future handed to it without polling it, so a test can
/// assert on how many sessions were queued before deciding whether, and
/// how, to drive them.
#[derive(Default)]
pub(crate) struct RecordingDriver<'host> {
    pub(crate) queued: RefCell<Vec<Pin<Box<dyn Future<Output = ()> + 'host>>>>,
}

impl<'host> SessionDriver<'host> for RecordingDriver<'host> {
    fn drive(&self, future: Pin<Box<dyn Future<Output = ()> + 'host>>) {
        self.queued.borrow_mut().push(future);
    }
}

#[test]
fn drive_queues_the_future_without_polling_it() {
    let polled = RefCell::new(false);
    let driver = RecordingDriver::default();
    driver.drive(Box::pin(async {
        *polled.borrow_mut() = true;
    }));
    assert_eq!(1, driver.queued.borrow().len());
    assert!(!*polled.borrow());
}
