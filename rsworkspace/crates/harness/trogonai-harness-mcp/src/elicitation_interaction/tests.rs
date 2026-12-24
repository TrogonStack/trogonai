use super::*;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

use crate::elicitation::{Operation, Wire};

/// Drives the real, now-async `respond` from a synchronous test body.
///
/// This is the exact shape `TerminalInputResponder::respond` must never
/// use in production: an outer `block_on` here is fine because nothing
/// above a plain `#[test]` fn is already running an executor. See
/// `crates/cli/trogonai_harness_cli/src/ask/bridge.rs` for the production caller and the
/// panic this file's async conversion exists to prevent there.
fn respond(origin: &InputOrigin<'_>, required: &InputRequired, options: Options<'_>) -> Result<String, Error> {
    futures_executor::block_on(super::respond(origin, required, options))
}

struct Scripted {
    answers: RefCell<VecDeque<String>>,
    asked: RefCell<Vec<String>>,
    fail_at: Option<usize>,
}

impl Scripted {
    fn new(answers: &[&str]) -> Self {
        Self {
            answers: RefCell::new(answers.iter().map(|answer| (*answer).to_owned()).collect()),
            asked: RefCell::new(Vec::new()),
            fail_at: None,
        }
    }

    fn failing_at(answers: &[&str], fail_at: usize) -> Self {
        Self {
            fail_at: Some(fail_at),
            ..Self::new(answers)
        }
    }

    fn asked(&self) -> Vec<String> {
        self.asked.borrow().clone()
    }

    fn last_question(&self) -> String {
        self.asked
            .borrow()
            .last()
            .cloned()
            .expect("at least one question was put")
    }
}

#[async_trait::async_trait(?Send)]
impl Questioner for Scripted {
    async fn ask(
        &self,
        entries: &[QuestionBatchEntry],
        _deadline_ms: i64,
        _cancel: Option<&AtomicBool>,
    ) -> Result<Option<Vec<String>>, QuestionError> {
        assert_eq!(entries.len(), 1, "questions are put one at a time");
        if self.fail_at == Some(self.asked.borrow().len()) {
            return Err(QuestionError::Failed);
        }
        self.asked.borrow_mut().push(entries[0].question.clone());
        Ok(self.answers.borrow_mut().pop_front().map(|answer| vec![answer]))
    }
}

struct Launcher {
    results: RefCell<VecDeque<bool>>,
    calls: Cell<usize>,
    broken: bool,
}

impl Launcher {
    fn new(results: &[bool]) -> Self {
        Self {
            results: RefCell::new(results.iter().copied().collect()),
            calls: Cell::new(0),
            broken: false,
        }
    }

    fn broken() -> Self {
        Self {
            broken: true,
            ..Self::new(&[])
        }
    }
}

#[async_trait::async_trait(?Send)]
impl Browser for Launcher {
    async fn open(&self, _url: &str) -> Result<bool, BrowserError> {
        self.calls.set(self.calls.get() + 1);
        if self.broken {
            return Err(BrowserError);
        }
        Ok(self.results.borrow_mut().pop_front().unwrap_or(true))
    }
}

fn origin_from(server_name: &str) -> InputOrigin<'_> {
    InputOrigin {
        wire: Wire::ModernMcp,
        server_name,
        operation: Operation::ToolsCall("fixture"),
        runtime_generation: 1,
        connection_generation: 1,
        client_generation: 1,
        catalog_generation: 1,
        request_generation: 1,
        auth_generation: 1,
        deadline_ms: i64::MAX,
        lifecycle_cancel_flag: None,
    }
}

fn origin() -> InputOrigin<'static> {
    origin_from("fixture")
}

fn required(input_requests_json: &str) -> InputRequired {
    InputRequired {
        input_requests_json: input_requests_json.to_owned(),
        ..InputRequired::default()
    }
}

fn forms() -> Capabilities {
    Capabilities { form: true, url: false }
}

fn urls() -> Capabilities {
    Capabilities { form: false, url: true }
}

const PROFILE_FORM: &str = r#"{"form":{"method":"elicitation/create","params":{"message":"Profile","requestedSchema":{"type":"object","properties":{"name":{"type":"string","minLength":3},"ratio":{"type":"number","minimum":0,"maximum":1},"age":{"type":"integer","minimum":18},"active":{"type":"boolean"},"color":{"type":"string","oneOf":[{"const":"red","title":"Red"},{"const":"blue","title":"Blue"}]},"tags":{"type":"array","items":{"type":"string","anyOf":[{"const":"a","title":"A"},{"const":"b","title":"B"}]},"minItems":1}},"required":["name","ratio","age","active","color","tags"]}}}}"#;

const DEFAULTS_FORM: &str = r#"{"form":{"method":"elicitation/create","params":{"message":"Defaults","requestedSchema":{"type":"object","properties":{"note":{"type":"string","default":"default-note"},"enabled":{"type":"boolean","default":true},"tags":{"type":"array","items":{"type":"string","enum":["a","b"]},"default":["a"]}},"required":["note","enabled","tags"]}}}}"#;

const AUTHORIZE_URL: &str = r#"{"url":{"method":"elicitation/create","params":{"mode":"url","message":"Authorize","url":"https://example.test/full?state=opaque"}}}"#;

#[test]
fn a_form_is_reviewed_value_by_value_before_it_is_sent() {
    let questioner = Scripted::new(&[
        "A1",
        "Edit",
        "Ada",
        "0.5",
        "42",
        "True",
        "[1] Red",
        "Include",
        "Exclude",
        "Edit",
        "Edit value",
        "Bea",
        "Keep current",
        "Keep current",
        "Keep current",
        "Keep current",
        "Edit value",
        "Exclude",
        "Include",
        "Submit",
    ]);
    let launcher = Launcher::new(&[]);
    let response = respond(
        &origin(),
        &required(PROFILE_FORM),
        Options::new(&questioner, &launcher, forms()),
    )
    .expect("the form was filled in and submitted");

    assert_eq!(
        response,
        r#"{"form":{"action":"accept","content":{"name":"Bea","ratio":0.5,"age":42,"active":true,"color":"red","tags":["b"]}}}"#
    );

    let review = questioner.last_question();
    for line in [
        "- name: \"Bea\"",
        "- ratio: 0.5",
        "- age: 42",
        "- active: true",
        "- color: \"red\"",
        "- tags: [\"b\"]",
    ] {
        assert!(
            review.contains(line),
            "the review showed every value it was about to send, but not {line}: {review}"
        );
    }
}

#[test]
fn a_value_the_schema_refuses_sends_the_form_round_again() {
    let questioner = Scripted::new(&["A1", "Cancel"]);
    let launcher = Launcher::new(&[]);
    let response = respond(
        &origin(),
        &required(PROFILE_FORM),
        Options::new(&questioner, &launcher, forms()),
    )
    .expect("withdrawing from a form is an answer, not a failure");

    assert_eq!(response, r#"{"form":{"action":"cancel"}}"#);
    assert!(
        questioner
            .last_question()
            .contains("did not satisfy the requested form constraints"),
        "a refused value is explained before the form is offered again"
    );
}

#[test]
fn every_default_can_be_taken_without_typing_any_of_them() {
    let questioner = Scripted::new(&["Use default", "Use default", "Use default", "Submit"]);
    let launcher = Launcher::new(&[]);
    let response = respond(
        &origin(),
        &required(DEFAULTS_FORM),
        Options::new(&questioner, &launcher, forms()),
    )
    .expect("a form of defaults is answerable by taking them");

    assert_eq!(
        response,
        r#"{"form":{"action":"accept","content":{"note":"default-note","enabled":true,"tags":["a"]}}}"#
    );
}

#[test]
fn a_form_can_be_declined_once_it_has_been_read() {
    let questioner = Scripted::new(&["Use default", "Use default", "Use default", "Decline"]);
    let launcher = Launcher::new(&[]);
    let response = respond(
        &origin(),
        &required(DEFAULTS_FORM),
        Options::new(&questioner, &launcher, forms()),
    )
    .expect("declining is an answer");

    assert_eq!(response, r#"{"form":{"action":"decline"}}"#);
}

#[test]
fn a_form_nobody_answers_is_withdrawn_rather_than_left_open() {
    let questioner = Scripted::new(&[]);
    let launcher = Launcher::new(&[]);
    let response = respond(
        &origin(),
        &required(DEFAULTS_FORM),
        Options::new(&questioner, &launcher, forms()),
    )
    .expect("an unanswered form cancels");

    assert_eq!(response, r#"{"form":{"action":"cancel"}}"#);
}

#[test]
fn the_words_skip_and_use_default_are_still_answerable_as_values() {
    let literals = r#"{"form":{"method":"elicitation/create","params":{"message":"Literal controls","requestedSchema":{"type":"object","properties":{"literalSkip":{"type":"string"},"literalDefault":{"type":"string","default":"fallback"}},"required":["literalDefault"]}}}}"#;
    let questioner = Scripted::new(&["Enter value", "Skip", "Enter value", "Use default", "Submit"]);
    let launcher = Launcher::new(&[]);
    let response = respond(
        &origin(),
        &required(literals),
        Options::new(&questioner, &launcher, forms()),
    )
    .expect("a value that reads like a control is still a value");

    assert_eq!(
        response,
        r#"{"form":{"action":"accept","content":{"literalSkip":"Skip","literalDefault":"Use default"}}}"#
    );
}

#[test]
fn a_choice_is_numbered_so_two_that_read_the_same_are_told_apart() {
    let titles = [
        "Skip",
        "Use default",
        "Duplicate",
        "Duplicate",
        "Collision\u{1b}[2J",
        "Collision\\x1b[2J",
    ];
    let values = [
        "Skip",
        "Use default",
        "value-3",
        "Duplicate",
        "escape-raw",
        "escape-literal",
    ];
    let choices: Vec<PresentedChoice> = titles
        .iter()
        .zip(values)
        .enumerate()
        .map(|(index, (title, value))| PresentedChoice {
            local_label: choice_label(index, title).expect("a title this short encodes"),
            wire_value: value.to_owned(),
        })
        .collect();

    for (choice, value) in choices.iter().zip(values) {
        assert_eq!(selected_choice_value(&choices, &choice.local_label), Some(value));
    }
    for control in ["Skip", "Use default", "Duplicate", "escape-raw"] {
        assert_eq!(
            selected_choice_value(&choices, control),
            None,
            "a wire value is never something the person could have picked"
        );
    }
    assert!(choices[4].local_label.ends_with("Collision\\x1b[2J"));
    assert!(choices[5].local_label.ends_with("Collision\\x1b[2J"));
    assert_ne!(choices[4].local_label, choices[5].local_label);
}

#[test]
fn a_url_nobody_consented_to_is_never_opened() {
    let punycode = r#"{"url":{"method":"elicitation/create","params":{"mode":"url","message":"Authorize","url":"https://xn--pple-43d.test/full?state=opaque"}}}"#;
    let questioner = Scripted::new(&["Decline"]);
    let launcher = Launcher::new(&[]);
    let response = respond(
        &origin(),
        &required(punycode),
        Options::new(&questioner, &launcher, urls()),
    )
    .expect("declining a URL is an answer");

    assert_eq!(response, r#"{"url":{"action":"decline"}}"#);
    assert_eq!(launcher.calls.get(), 0);
    let question = questioner.last_question();
    assert!(question.contains("Target host: xn--pple-43d.test"));
    assert!(question.contains("Warning: This host uses Punycode and may disguise its destination."));
}

#[test]
fn a_browser_that_would_not_open_offers_to_carry_on_by_hand() {
    let questioner = Scripted::new(&["Open URL", "Continue manually"]);
    let launcher = Launcher::new(&[false]);
    let response = respond(
        &origin(),
        &required(AUTHORIZE_URL),
        Options::new(&questioner, &launcher, urls()),
    )
    .expect("carrying on by hand is an answer");

    assert_eq!(response, r#"{"url":{"action":"accept"}}"#);
    assert_eq!(launcher.calls.get(), 1);
}

#[test]
fn a_browser_that_opens_on_the_second_try_still_counts_as_opened() {
    let questioner = Scripted::new(&["Open URL", "Retry browser"]);
    let launcher = Launcher::new(&[false, true]);
    let response = respond(
        &origin(),
        &required(AUTHORIZE_URL),
        Options::new(&questioner, &launcher, urls()),
    )
    .expect("a retry that works is an answer");

    assert_eq!(response, r#"{"url":{"action":"accept"}}"#);
    assert_eq!(launcher.calls.get(), 2);
}

#[test]
fn a_browser_that_keeps_failing_gives_up_instead_of_asking_forever() {
    let questioner = Scripted::new(&[
        "Open URL",
        "Retry browser",
        "Retry browser",
        "Retry browser",
        "Retry browser",
    ]);
    let launcher = Launcher::new(&[false, false, false, false, false]);
    let response = respond(
        &origin(),
        &required(AUTHORIZE_URL),
        Options::new(&questioner, &launcher, urls()),
    )
    .expect("giving up is an answer");

    assert_eq!(response, r#"{"url":{"action":"cancel"}}"#);
    assert_eq!(
        launcher.calls.get(),
        1 + BROWSER_RETRIES,
        "the first attempt plus every retry the flow allows"
    );
}

#[test]
fn a_question_that_could_not_be_put_is_told_apart_from_one_nobody_answered() {
    let questioner = Scripted::failing_at(&[], 0);
    let launcher = Launcher::new(&[]);
    let refused = respond(
        &origin(),
        &required(AUTHORIZE_URL),
        Options::new(&questioner, &launcher, urls()),
    )
    .expect_err("a question that cannot be put is not an unanswered one");

    assert_eq!(refused, Error::QuestionFailed);
}

#[test]
fn a_host_that_cannot_be_asked_to_open_a_browser_is_not_a_browser_that_said_no() {
    let questioner = Scripted::new(&["Open URL"]);
    let launcher = Launcher::broken();
    let refused = respond(
        &origin(),
        &required(AUTHORIZE_URL),
        Options::new(&questioner, &launcher, urls()),
    )
    .expect_err("a host that cannot be asked ends the flow");

    assert_eq!(refused, Error::BrowserOpenFailed);
}

#[test]
fn a_mode_this_side_cannot_render_is_refused_before_anybody_is_asked() {
    let questioner = Scripted::new(&["Open URL"]);
    let launcher = Launcher::new(&[]);
    let refused = respond(
        &origin(),
        &required(AUTHORIZE_URL),
        Options::new(&questioner, &launcher, forms()),
    )
    .expect_err("a URL request needs a side that can open URLs");

    assert_eq!(refused, Error::Elicitation(elicitation::Error::UnsupportedMode));
    assert!(questioner.asked().is_empty());
}

const LEGACY_PAIR: &str = r#"{"first":{"method":"elicitation/create","params":{"mode":"url","message":"One","url":"https://one.test/","elicitationId":"one"}},"second":{"method":"elicitation/create","params":{"mode":"url","message":"Two","url":"https://two.test/","elicitationId":"two"}}}"#;

fn awaiting_completion(signal: &std::sync::Arc<LegacyUrlCompletionSignal>) -> InputRequired {
    InputRequired {
        input_requests_json: LEGACY_PAIR.to_owned(),
        legacy_retry_without_responses: true,
        legacy_url_phase: LegacyUrlPhase::AwaitCompletion,
        legacy_url_completion_signal: Some(std::sync::Arc::clone(signal)),
        ..InputRequired::default()
    }
}

fn legacy_origin() -> InputOrigin<'static> {
    InputOrigin {
        wire: Wire::LegacyMcp202511,
        ..origin()
    }
}

#[test]
fn a_person_saying_they_finished_answers_for_every_url_at_once() {
    let signal = std::sync::Arc::new(LegacyUrlCompletionSignal::new());
    let questioner = Scripted::new(&["I completed it / Retry"]);
    let launcher = Launcher::new(&[]);
    let response = respond(
        &legacy_origin(),
        &awaiting_completion(&signal),
        Options::new(&questioner, &launcher, urls()),
    )
    .expect("saying it is done is an answer");

    assert_eq!(
        response,
        r#"{"first":{"action":"accept"},"second":{"action":"accept"}}"#
    );
    assert_eq!(launcher.calls.get(), 0, "consent was given on the way in");
}

#[test]
fn a_server_that_confirms_first_saves_the_person_the_question() {
    let signal = std::sync::Arc::new(LegacyUrlCompletionSignal::new());
    signal.set_status(LegacyUrlCompletionStatus::Completed);
    signal.wake();
    let questioner = Scripted::new(&[]);
    let launcher = Launcher::new(&[]);
    let response = respond(
        &legacy_origin(),
        &awaiting_completion(&signal),
        Options::new(&questioner, &launcher, urls()),
    )
    .expect("a confirmed flow needs nobody");

    assert_eq!(
        response,
        r#"{"first":{"action":"accept"},"second":{"action":"accept"}}"#
    );
    assert!(
        questioner.asked().is_empty(),
        "nobody is asked about something the server already settled"
    );
}

#[test]
fn a_flow_that_was_abandoned_answers_that_way_without_asking() {
    let signal = std::sync::Arc::new(LegacyUrlCompletionSignal::new());
    signal.set_status(LegacyUrlCompletionStatus::Cancelled);
    let questioner = Scripted::new(&[]);
    let launcher = Launcher::new(&[]);
    let response = respond(
        &legacy_origin(),
        &awaiting_completion(&signal),
        Options::new(&questioner, &launcher, urls()),
    )
    .expect("an abandoned flow is settled");

    assert_eq!(
        response,
        r#"{"first":{"action":"cancel"},"second":{"action":"cancel"}}"#
    );
    assert!(questioner.asked().is_empty());
}

#[test]
fn text_a_server_wrote_reaches_the_person_with_its_escapes_shown() {
    let escaped = terminal_safe("bad\u{1b}]52;c;x\u{7}\u{85}\nline").expect("text this short is shown, not refused");
    assert_eq!(escaped, "bad\\x1b]52;c;x\\x07\\u{0085}\\x0aline");
}

#[test]
fn a_server_name_full_of_escapes_is_shown_escaped_not_obeyed() {
    let questioner = Scripted::new(&["Decline"]);
    let launcher = Launcher::new(&[]);
    let response = respond(
        &origin_from("server\u{1b}]52;c;name\u{7}"),
        &required(AUTHORIZE_URL),
        Options::new(&questioner, &launcher, urls()),
    )
    .expect("declining is an answer");

    assert_eq!(response, r#"{"url":{"action":"decline"}}"#);
    assert!(
        questioner.last_question().contains("server\\x1b]52;c;name\\x07"),
        "the name was shown as text: {}",
        questioner.last_question()
    );
}

#[test]
fn a_request_set_with_nothing_in_it_is_not_a_question() {
    let questioner = Scripted::new(&[]);
    let launcher = Launcher::new(&[]);
    let refused = respond(&origin(), &required("{}"), Options::new(&questioner, &launcher, urls()))
        .expect_err("an empty request set asks nothing");

    assert_eq!(refused, Error::UnsupportedInputRequest);
}
