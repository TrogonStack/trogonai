//! Unit tests for the Pi style.

use std::path::Path;

use trogonai_harness_agent::runtime_config::{HistoryStrategy, StepPacing};
use trogonai_harness_config::MaxAgentSteps;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_style::{InstructionPlacement, OutputShape, SessionFiles};

use super::{PI_INSTRUCTION_FILES, PI_SYSTEM_PROMPT, pi};

#[test]
fn the_prompt_is_the_identity_and_nothing_else() {
    let paths = SessionFiles::in_directory(Path::new("/profile/sessions/s-1"));

    let policy = (pi().definition)(&paths).policy();

    assert_eq!(
        policy.shared().system_prompt(),
        "You are a coding agent working in the repository at the current directory. You have four tools: read a file, run a bash command, edit a file by replacing exact text, and write a whole file. Prefer reading before editing, keep changes small, and verify them by running the project's own checks. When you are done, reply briefly with what you changed."
    );
    assert_eq!(policy.shared().system_prompt(), PI_SYSTEM_PROMPT);
    assert_eq!(policy.shared().turn_guidance(), "");
    assert_eq!(policy.shared().finish_review(), None);
}

#[test]
fn pi_offers_read_bash_edit_and_write_shaped_like_a_tail() {
    let style = pi();

    let tools = (style.tools)(style.output);

    let names: Vec<String> = tools.iter().map(|tool| tool.spec().name.to_string()).collect();
    assert_eq!(names, ["read", "bash", "edit", "write"]);
    assert_eq!(style.output, OutputShape::pi());
}

#[test]
fn pi_summarizes_near_the_window_says_nothing_and_asks_nothing() {
    let style = pi();

    assert_eq!(style.history, HistoryStrategy::Summarize { reserve: 16_384 });
    assert_eq!(style.pacing, StepPacing::Silent);
    assert_eq!(style.permission, PermissionMode::Yolo);
    assert_eq!(style.steps, MaxAgentSteps::Unbounded);
    assert!(!style.notes_review);
    assert!(style.call_hook.is_none(), "nothing runs around a model call");
    assert!(!style.title_call, "no side call names the session");
    assert_eq!(style.instruction_files, PI_INSTRUCTION_FILES);
    assert_eq!(style.instruction_placement, InstructionPlacement::InSystemPrompt);
}
