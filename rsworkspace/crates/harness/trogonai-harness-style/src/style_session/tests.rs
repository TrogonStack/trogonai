//! Unit tests for the `style_session` module.

use trogonai_harness_output::session_event::{SessionEvent, SessionObserver, TextOrigin};
use trogonai_harness_types::{SessionId, ToolCallId, ToolName, TurnId, TurnPresentationOutcome};

use std::path::Path;
use std::rc::Rc;

use futures_executor::block_on;
use trogonai_harness_host::memory::MemoryFileSystem;

use crate::instructions::{
    InstructionDiscovery, InstructionGrant, InstructionTrust, InstructionWalk, discover_instructions,
};
use crate::opening::{Opening, OpeningFacts, OpeningKind, SkillCollision, compose_opening};
use crate::style::InstructionPlacement;

use super::{Observed, StyleSessionError, prompt_with_discovered, prompt_with_opening, session_files};

#[test]
fn a_portable_session_requires_a_private_directory_separate_from_the_workspace() {
    let root = if cfg!(windows) {
        Path::new("C:/")
    } else {
        Path::new("/")
    };
    let work = root.join("work");
    let workspace = work.as_path();
    assert!(matches!(
        session_files(None, None, workspace),
        Err(StyleSessionError::NoDirectory)
    ));
    for directory in [
        root.to_owned(),
        work.clone(),
        work.join("private"),
        "relative".into(),
        root.join("private/../work"),
    ] {
        assert!(matches!(
            session_files(None, Some(&directory), workspace),
            Err(StyleSessionError::InvalidDirectory)
        ));
    }
    let private = root.join("private");
    let files = session_files(None, Some(&private), workspace).expect("separate storage");
    assert_eq!(files.transcript().parent(), Some(private.as_path()));
    let existing = Path::new("/existing");
    let files = session_files(Some(existing), Some(&private), workspace).expect("runtime owns its directory");
    assert_eq!(files.transcript().parent(), Some(existing));
}

#[test]
fn observing_source_events_preserves_the_style_reply() {
    let observed = Observed::default();
    let listener = Rc::new(Observed::default());
    *observed.listener.borrow_mut() = Some(listener.clone());
    text(&observed, TextOrigin::Assistant, "done");
    assert_eq!(observed.take().answer, "done");
    assert_eq!(listener.take().answer, "done");
}

fn session() -> SessionId {
    SessionId::new("style-session").expect("fixed session id")
}

fn turn() -> TurnId {
    TurnId::new(1)
}

fn text(observed: &Observed, origin: TextOrigin, text: &str) {
    observed.observe(
        &session(),
        turn(),
        SessionEvent::TextChunk {
            origin,
            text: text.to_owned(),
        },
    );
}

fn tool_started(observed: &Observed) {
    observed.observe(
        &session(),
        turn(),
        SessionEvent::ToolStarted {
            call_id: ToolCallId::new("call-1").expect("fixed call id"),
            tool_name: ToolName::from_static("bash"),
            arguments_json: None,
        },
    );
}

fn finished(observed: &Observed, outcome: TurnPresentationOutcome) {
    observed.observe(&session(), turn(), SessionEvent::TurnFinished { outcome });
}

#[test]
fn the_answer_is_the_text_after_the_last_tool_call() {
    let observed = Observed::default();

    text(&observed, TextOrigin::Assistant, "Let me look.");
    tool_started(&observed);
    text(&observed, TextOrigin::Assistant, "All ");
    text(&observed, TextOrigin::Assistant, "done.");
    finished(&observed, TurnPresentationOutcome::Completed);
    let turn = observed.take();

    assert_eq!(turn.answer, "All done.");
    assert_eq!(turn.failure, None);
}

#[test]
fn notices_are_kept_apart_from_the_answer_in_order() {
    let observed = Observed::default();

    text(&observed, TextOrigin::Operational, "[call 1] first");
    text(&observed, TextOrigin::Assistant, "done");
    text(&observed, TextOrigin::Operational, "[call 2] second");
    let turn = observed.take();

    assert_eq!(turn.answer, "done");
    assert_eq!(turn.notices, ["[call 1] first", "[call 2] second"]);
}

#[test]
fn an_error_is_the_failure_the_turn_ends_with() {
    let observed = Observed::default();

    observed.observe(
        &session(),
        turn(),
        SessionEvent::Error {
            message: "provider refused".to_owned(),
        },
    );
    finished(&observed, TurnPresentationOutcome::Failed);

    assert_eq!(observed.take().failure.as_deref(), Some("provider refused"));
}

#[test]
fn a_new_prompt_starts_from_nothing() {
    let observed = Observed::default();
    text(&observed, TextOrigin::Assistant, "old answer");
    finished(&observed, TurnPresentationOutcome::Interrupted);

    observed.begin();
    let turn = observed.take();

    assert_eq!(turn.answer, "");
    assert!(turn.notices.is_empty());
    assert_eq!(turn.failure, None);
}

#[test]
fn first_prompt_guidance_is_not_repeated_after_resume() {
    let files = MemoryFileSystem::new().with_file("/w/AGENTS.md", "Run the tests.\n");
    let names = ["AGENTS.md", "CLAUDE.md"];
    let found = block_on(discover_instructions(
        &files,
        &InstructionDiscovery::workspace_root(Path::new("/w"), &names),
    ))
    .expect("workspace guidance reads");
    let first = prompt_with_discovered(InstructionPlacement::BeforeFirstPrompt, 0, &found, "Fix the bug.");
    let after_resume = prompt_with_discovered(InstructionPlacement::BeforeFirstPrompt, 1, &found, "Keep going.");

    assert_eq!(
        first,
        "<instructions source=\"AGENTS.md\">\nRun the tests.\n</instructions>\n\nFix the bug."
    );
    assert_eq!(after_resume, "Keep going.");
    assert!(!after_resume.contains("<instructions source="));
}

#[test]
fn first_user_opening_is_placed_once_and_not_after_resume() {
    let files = MemoryFileSystem::new().with_file("/w/AGENTS.md", "Run the tests.\n");
    let workspace = Path::new("/w");
    let discovery = InstructionDiscovery {
        workspace,
        cwd: Some(workspace),
        project_root: Some(workspace),
        user_file: None,
        agent_dir: None,
        grant: InstructionGrant::only(workspace),
        trust: InstructionTrust::Trusted,
        walk: InstructionWalk::ProjectRootToCwd,
        project_names: &["AGENTS.md", "CLAUDE.md"],
        strip_bom: false,
        shadows: &[],
    };
    let opening = Opening {
        kind: OpeningKind::FirstUser,
        collision: SkillCollision::LaterWins,
        max_instruction_chars: Some(40_000),
        facts: OpeningFacts {
            cwd: workspace,
            date: Some("2026-12-13"),
            os: Some("macos"),
            arch: Some("aarch64"),
            shell: Some("zsh"),
            git_root: Some(workspace),
            model: None,
            tools: &["bash"],
            docs: None,
            integrations: &[],
            include_environment: true,
        },
        skill_roots: &[],
        replace_candidates: &[],
        append_candidates: &[],
    };
    let composed = block_on(compose_opening(&files, &discovery, &opening)).expect("opening composes");

    let first = prompt_with_opening(0, Some(&composed), "Fix the bug.");
    let after_resume = prompt_with_opening(1, Some(&composed), "Keep going.");

    assert!(first.starts_with("<context>"), "{first}");
    assert!(first.contains("cwd: /w"), "{first}");
    assert!(first.contains("Run the tests."), "{first}");
    assert!(first.ends_with("Fix the bug."), "{first}");
    assert_eq!(after_resume, "Keep going.");
    assert!(!after_resume.contains("<context>"));
}
