use std::sync::Mutex;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_types::Message;

use super::*;
use crate::tool_batch::tests::{Described, call};

/// A registry holding one tool of each kind these tests ask about.
fn registry() -> Registry {
    let mut registry = Registry::new();
    for one in [
        Described::registered("read_file", ToolActivityKind::Read),
        Described::registered("ask_user_question", ToolActivityKind::Ask),
    ] {
        registry.register(one).expect("distinct names");
    }
    registry
}

/// Everything the person watching was handed.
#[derive(Default)]
struct Watching {
    emitted: Mutex<Vec<String>>,
}

impl Watching {
    fn shown(&self) -> Vec<String> {
        self.emitted.lock().expect("no panic held the text").clone()
    }
}

#[async_trait(?Send)]
impl TextEmitter for Watching {
    async fn push_text(&self, emission: TextEmission) {
        self.emitted
            .lock()
            .expect("no panic held the text")
            .push(emission.text().to_owned());
    }
}

/// Runs `steps` steps, each saying whatever its entry says.
fn ran(spoke: &[bool]) -> SilentSteps {
    let mut silent = SilentSteps::new();
    for said_something in spoke {
        silent.stepped(*said_something);
    }
    silent
}

#[test]
fn a_step_that_narrated_its_work_is_given_a_break_after_it() {
    let watching = Watching::default();
    let mut silent = SilentSteps::new();

    block_on(close_step_narration(
        &watching,
        &registry(),
        &mut silent,
        true,
        &[call("c1", "read_file")],
    ));

    assert_eq!(watching.shown(), vec!["\n"]);
    assert_eq!(silent.run(), 0);
}

#[test]
fn a_step_that_opens_by_asking_the_person_does_not_break_above_the_question() {
    let watching = Watching::default();
    let mut silent = SilentSteps::new();

    block_on(close_step_narration(
        &watching,
        &registry(),
        &mut silent,
        true,
        &[call("c1", "ask_user_question"), call("c2", "read_file")],
    ));

    assert!(watching.shown().is_empty());
}

#[test]
fn a_step_that_asks_only_after_doing_something_else_still_breaks() {
    let watching = Watching::default();
    let mut silent = SilentSteps::new();

    block_on(close_step_narration(
        &watching,
        &registry(),
        &mut silent,
        true,
        &[call("c1", "read_file"), call("c2", "ask_user_question")],
    ));

    assert_eq!(watching.shown(), vec!["\n"]);
}

#[test]
fn a_step_that_said_nothing_is_counted_and_shown_nothing() {
    let watching = Watching::default();
    let mut silent = SilentSteps::new();

    block_on(close_step_narration(
        &watching,
        &registry(),
        &mut silent,
        false,
        &[call("c1", "read_file")],
    ));

    assert!(watching.shown().is_empty());
    assert_eq!(silent.run(), 1);
}

#[test]
fn the_request_reads_as_a_reply_to_the_step_that_prompted_it() {
    let mut suffix = TurnSuffix::new();
    let tracer = Tracer::disabled();

    append_account_request(
        &tracer,
        &mut suffix,
        ran(&[false, false]),
        Some("half a thought".to_owned()),
    );

    let carried: Vec<&str> = suffix.messages().iter().filter_map(Message::content).collect();
    assert_eq!(carried, vec!["half a thought", SUMMARIZE_WHAT_YOU_DID]);
}
