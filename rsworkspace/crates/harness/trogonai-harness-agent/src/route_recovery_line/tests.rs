use std::sync::Mutex;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_types::RouteRecoveryKind;

use super::*;

#[derive(Debug, Default)]
struct Screen {
    drawn: Mutex<Vec<String>>,
}

impl Screen {
    fn drawn(&self) -> Vec<String> {
        self.drawn.lock().expect("nothing else holds this").clone()
    }
}

#[async_trait(?Send)]
impl RouteRecoverySink for Screen {
    async fn show(&self, _status: RouteRecoveryStatus) {
        self.drawn
            .lock()
            .expect("nothing else holds this")
            .push("shown".to_owned());
    }

    async fn clear(&self) {
        self.drawn
            .lock()
            .expect("nothing else holds this")
            .push("cleared".to_owned());
    }
}

fn a_status() -> RouteRecoveryStatus {
    RouteRecoveryStatus::new(RouteRecoveryKind::ManualRecoveredWithoutFast)
}

#[test]
fn a_line_that_went_up_comes_down() {
    let screen = Screen::default();
    let mut line = RouteRecoveryLine::new();
    block_on(line.show(&screen, a_status()));
    assert!(line.shown());
    block_on(line.take_down(&screen));
    assert!(!line.shown());
    assert_eq!(screen.drawn(), vec!["shown", "cleared"]);
}

#[test]
fn a_turn_that_never_showed_anything_clears_nothing() {
    let screen = Screen::default();
    let mut line = RouteRecoveryLine::new();
    block_on(line.take_down(&screen));
    assert!(screen.drawn().is_empty());
}

#[test]
fn a_line_is_only_taken_down_once() {
    let screen = Screen::default();
    let mut line = RouteRecoveryLine::new();
    block_on(line.show(&screen, a_status()));
    block_on(line.take_down(&screen));
    block_on(line.take_down(&screen));
    assert_eq!(screen.drawn(), vec!["shown", "cleared"]);
}
