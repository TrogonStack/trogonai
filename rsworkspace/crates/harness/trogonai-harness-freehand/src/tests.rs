//! Unit tests for the FreeHand style.

use std::path::Path;

use trogonai_harness_agent::runtime_config::{HistoryStrategy, StepPacing};
use trogonai_harness_config::MaxAgentSteps;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_style::{FREEHAND_INSTRUCTION_FILES, InstructionPlacement, OutputShape, SessionFiles};

use super::{FREEHAND_STEP_LIMIT, freehand, system_prompt};

#[test]
fn the_prompt_names_the_session_files_by_absolute_path() {
    let paths = SessionFiles::in_directory(Path::new("/profile/sessions/s-1"));

    assert_eq!(
        system_prompt(&paths),
        "You are working in a software repository through one tool, `bash`, which runs a command in the repository root and returns its output and exit code. Read, edit, build and test by running commands.\n\
         The whole conversation so far is kept as JSON at /profile/sessions/s-1/transcript.json. You may read it, and you may rewrite it to drop or shorten earlier content you no longer need; the next request is built from your edited copy. If the provider refuses an edited copy, the last accepted one comes back and you are told why.\n\
         After each model call, a line in /profile/sessions/s-1/transcript.log records the call number, context size, tokens used, cost and elapsed time.\n\
         When the task is done, reply with a short summary of what you changed and how you checked it, and make no tool call."
    );
}

#[test]
fn the_definition_holds_the_prompt_and_nothing_else() {
    let paths = SessionFiles::in_directory(Path::new("/profile/sessions/s-1"));

    let policy = (freehand().definition)(&paths).policy();

    assert_eq!(policy.shared().system_prompt(), system_prompt(&paths));
    assert_eq!(policy.shared().turn_guidance(), "");
    assert_eq!(policy.shared().finish_review(), None);
}

#[test]
fn freehand_offers_bash_alone_shaped_to_forty_thousand_characters() {
    let style = freehand();

    let tools = (style.tools)(style.output);

    let names: Vec<String> = tools.iter().map(|tool| tool.spec().name.to_string()).collect();
    assert_eq!(names, ["bash"]);
    assert_eq!(style.output, OutputShape::freehand());
}

#[test]
fn freehand_keeps_everything_says_nothing_and_asks_nothing() {
    let style = freehand();

    assert_eq!(style.history, HistoryStrategy::Whole);
    assert_eq!(style.pacing, StepPacing::Silent);
    assert_eq!(style.permission, PermissionMode::Yolo);
    assert_eq!(style.steps, MaxAgentSteps::from_count(FREEHAND_STEP_LIMIT));
    assert!(!style.notes_review);
    assert!(style.call_hook.is_some(), "the transcript file runs around every call");
    assert!(!style.title_call, "no side call names the session");
    assert_eq!(style.instruction_files, FREEHAND_INSTRUCTION_FILES);
    assert_eq!(style.instruction_placement, InstructionPlacement::BeforeFirstPrompt);
}
