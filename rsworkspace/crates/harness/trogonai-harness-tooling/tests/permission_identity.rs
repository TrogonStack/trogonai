#![allow(clippy::expect_used)]

//! What a remembered answer about one file mutation covers.

use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_contracts::mutation::MutationInput;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_permissions::mutation::FileTargetPreparer;
use trogonai_harness_permissions::target::{CallTarget, CallTargets, TargetRole};
use trogonai_harness_permissions::{RuleKey, RuleKind, authorize_prepared};
use trogonai_harness_tooling::command_admission::CommandContext;
use trogonai_harness_tooling::{
    CallSubject, MutationBinding, approved_change, call_rule_key, file_mutation_display_identity,
    file_mutation_rule_key, prepared_mutation,
};
use trogonai_harness_types::{ContentHash, ToolCall, ToolCallId, ToolName};
use trogonai_harness_workspace::WorkspaceRoot;

const PATH: &str = "/ws/note.txt";

fn write(content: &str) -> MutationInput {
    MutationInput::Write {
        path: "note.txt".to_owned(),
        content: content.to_owned(),
    }
}

fn edit(old: &str, new: &str) -> MutationInput {
    MutationInput::Edit {
        path: "note.txt".to_owned(),
        old_string: old.to_owned(),
        new_string: new.to_owned(),
    }
}

/// The key a call would be remembered under, taken the way admission takes it.
fn key_of(files: &MemoryFileSystem, arguments: &str, input: &MutationInput) -> RuleKey {
    let root = WorkspaceRoot::new("/ws").expect("an absolute root");
    let preparer = FileTargetPreparer::new(Arc::new(files.clone()));
    let targets =
        authorize_prepared(block_on(preparer.prepare(&root, input)).expect("the path resolves inside the workspace"));
    let change = block_on(approved_change(files, input, &targets)).expect("the file can be read");
    let prepared = prepared_mutation(&change, MutationBinding::new("q-call", arguments), input, targets)
        .expect("the change can be shown");
    file_mutation_rule_key(&prepared).expect("the identity fits")
}

fn shown(files: &MemoryFileSystem, input: &MutationInput) -> String {
    let root = WorkspaceRoot::new("/ws").expect("an absolute root");
    let preparer = FileTargetPreparer::new(Arc::new(files.clone()));
    let targets =
        authorize_prepared(block_on(preparer.prepare(&root, input)).expect("the path resolves inside the workspace"));
    let change = block_on(approved_change(files, input, &targets)).expect("the file can be read");
    let prepared = prepared_mutation(&change, MutationBinding::new("q-call", "{}"), input, targets)
        .expect("the change can be shown");
    let identity = file_mutation_display_identity(&prepared).expect("the identity fits");
    identity.text().expect("the identity is text").to_owned()
}

fn workspace(before: &str) -> MemoryFileSystem {
    MemoryFileSystem::new().with_file(PATH, before)
}

#[test]
fn the_same_call_against_the_same_file_is_the_same_question() {
    let files = workspace("before\n");
    let arguments = r#"{"path":"note.txt","content":"after\n"}"#;

    assert_eq!(
        key_of(&files, arguments, &write("after\n")),
        key_of(&files, arguments, &write("after\n"))
    );
}

#[test]
fn an_answer_about_a_file_is_an_answer_about_this_change_to_it() {
    let files = workspace("before\n");

    assert_ne!(
        key_of(&files, r#"{"path":"note.txt","content":"after\n"}"#, &write("after\n")),
        key_of(
            &files,
            r#"{"path":"note.txt","content":"something else\n"}"#,
            &write("something else\n")
        )
    );
}

#[test]
fn the_same_change_to_a_file_that_now_holds_something_else_is_a_new_question() {
    let arguments = r#"{"path":"note.txt","content":"after\n"}"#;

    assert_ne!(
        key_of(&workspace("before\n"), arguments, &write("after\n")),
        key_of(&workspace("moved on\n"), arguments, &write("after\n"))
    );
}

#[test]
fn creating_a_file_is_not_the_same_question_as_replacing_one() {
    let arguments = r#"{"path":"note.txt","content":"after\n"}"#;
    let missing = MemoryFileSystem::new().with_directory("/ws");

    assert_ne!(
        key_of(&missing, arguments, &write("after\n")),
        key_of(&workspace("before\n"), arguments, &write("after\n"))
    );
}

#[test]
fn arguments_that_reach_the_same_file_by_different_words_are_different_questions() {
    let files = workspace("before\n");

    assert_ne!(
        key_of(&files, r#"{"path":"note.txt","content":"after\n"}"#, &write("after\n")),
        key_of(
            &files,
            r#"{"path":"./note.txt","content":"after\n"}"#,
            &write("after\n")
        )
    );
}

#[test]
fn two_tools_that_would_leave_the_same_text_are_still_two_questions() {
    let files = workspace("before\n");

    assert_ne!(
        key_of(&files, r#"{"path":"note.txt","content":"after\n"}"#, &write("after\n")),
        key_of(
            &files,
            r#"{"path":"note.txt","content":"after\n"}"#,
            &edit("before", "after")
        )
    );
}

#[test]
fn a_key_answers_only_for_file_mutations() {
    let key = key_of(
        &workspace("before\n"),
        r#"{"path":"note.txt","content":"after\n"}"#,
        &write("after\n"),
    );

    assert_eq!(key.kind(), RuleKind::FileMutation);
}

#[test]
fn every_field_is_written_behind_its_own_length() {
    let key = key_of(
        &workspace("before\n"),
        r#"{"path":"note.txt","content":"after\n"}"#,
        &write("after\n"),
    );
    let bytes = key.canonical().as_bytes();

    let version = b"trogonai-permission-state-file-v1";
    assert_eq!(&bytes[..8], &(version.len() as u64).to_be_bytes());
    assert_eq!(&bytes[8..8 + version.len()], version);
}

#[test]
fn a_person_reading_their_rules_is_shown_the_change_not_the_digest_of_it() {
    let files = workspace("before\n");

    let identity = shown(&files, &write("after\n"));

    let before = ContentHash::of(b"before\n");
    let after = ContentHash::of(b"after\n");
    let hex = |hash: &ContentHash| {
        hash.as_bytes()[..8]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    };
    assert_eq!(
        identity,
        format!("write_file note.txt preimage={} after={}", hex(&before), hex(&after))
    );
}

#[test]
fn a_file_that_was_not_there_is_shown_as_not_having_been_there() {
    let missing = MemoryFileSystem::new().with_directory("/ws");

    let identity = shown(&missing, &write("after\n"));

    assert!(
        identity.starts_with("write_file note.txt preimage=absent after="),
        "{identity}"
    );
}

/// A command the way admission would hand it over.
fn command(line: &str) -> CommandContext {
    CommandContext::new(line, "/ws", false, TargetOs::MacOs)
}

fn shell_call() -> ToolCall {
    ToolCall::local(
        ToolCallId::new("q-call").expect("a static call id"),
        ToolName::new("run_command").expect("a static tool name"),
        r#"{"command":"ls"}"#.to_owned(),
    )
}

fn structured_call(arguments_json: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("q-call").expect("a static call id"),
        ToolName::new("read_file").expect("a static tool name"),
        arguments_json.to_owned(),
    )
}

fn targets(path: &str) -> CallTargets {
    CallTargets::one(TargetRole::Target, CallTarget::new(path))
}

#[test]
fn the_same_command_in_the_same_place_is_the_same_question() {
    let context = command("ls");

    let key = call_rule_key(&shell_call(), CallSubject::Command(&context)).expect("a key");

    assert_eq!(
        key,
        call_rule_key(&shell_call(), CallSubject::Command(&command("ls"))).expect("a key")
    );
    assert_eq!(key.kind(), RuleKind::Command);
}

#[test]
fn everything_that_changes_what_running_it_does_changes_the_question() {
    let base = command("ls");
    let key = |context: &CommandContext| call_rule_key(&shell_call(), CallSubject::Command(context)).expect("a key");
    let mut elsewhere = base.clone();
    elsewhere.resolved_cwd = "/other".to_owned();
    let mut detached = base.clone();
    detached.background = true;
    let mut linux = base.clone();
    linux.target_os = TargetOs::Linux;

    assert_ne!(key(&base), key(&command("ls -la")));
    assert_ne!(key(&base), key(&elsewhere));
    assert_ne!(key(&base), key(&detached));
    assert_ne!(key(&base), key(&linux));
}

#[test]
fn a_structured_call_is_remembered_by_its_arguments_and_what_they_name() {
    let call = structured_call(r#"{"path":"note.txt"}"#);
    let key = call_rule_key(&call, CallSubject::Structured(&targets("/ws/note.txt"))).expect("a key");

    assert_eq!(key.kind(), RuleKind::StructuredTool);
    assert_eq!(
        key,
        call_rule_key(&call, CallSubject::Structured(&targets("/ws/note.txt"))).expect("a key")
    );
    assert_ne!(
        key,
        call_rule_key(
            &structured_call(r#"{"path":"other.txt"}"#),
            CallSubject::Structured(&targets("/ws/note.txt"))
        )
        .expect("a key")
    );
    assert_ne!(
        key,
        call_rule_key(&call, CallSubject::Structured(&targets("/ws/other.txt"))).expect("a key")
    );
}

#[test]
fn a_command_and_a_structured_call_never_share_a_question() {
    let context = command("ls");
    let as_command = call_rule_key(&shell_call(), CallSubject::Command(&context)).expect("a key");
    let as_structured = call_rule_key(&shell_call(), CallSubject::Structured(&targets("/ws/note.txt"))).expect("a key");

    assert_ne!(as_command, as_structured);
    assert_ne!(as_command.kind(), as_structured.kind());
}

/// Whether a call is a change to a file is read from its tool's declaration by
/// the caller, which keys a declared change by [`file_mutation_rule_key`]
/// instead. The call's identity never guesses it from the name.
#[test]
fn a_call_is_keyed_by_what_it_is_handed_not_by_what_it_is_called() {
    let call = ToolCall::local(
        ToolCallId::new("q-call").expect("a static call id"),
        ToolName::new("write_file").expect("a static tool name"),
        r#"{"path":"note.txt","content":"after\n"}"#.to_owned(),
    );

    let key = call_rule_key(&call, CallSubject::Structured(&targets("/ws/note.txt")))
        .expect("a name alone does not make a call a change to a file");

    assert_eq!(key.kind(), RuleKind::StructuredTool);
}

#[test]
fn a_call_says_which_shape_of_identity_it_is_before_anything_else() {
    let context = command("ls");
    let key = call_rule_key(&shell_call(), CallSubject::Command(&context)).expect("a key");

    let version = b"trogonai-permission-state-v1";
    let mut expected = (version.len() as u64).to_be_bytes().to_vec();
    expected.extend_from_slice(version);
    assert!(key.canonical().as_bytes().starts_with(&expected));
}
