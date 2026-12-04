use super::*;

fn root() -> WorkspaceRoot {
    WorkspaceRoot::new("/w").expect("an absolute root")
}

fn shown(target: &str, kind: TargetKind) -> String {
    TargetDisplay::for_policy(&root(), &CallTarget::new(target), kind)
        .as_str()
        .to_owned()
}

#[test]
fn a_file_in_the_workspace_is_shown_without_the_part_every_file_shares() {
    assert_eq!(shown("/w/src/main.rs", TargetKind::ExistingPath), "src/main.rs");
}

#[test]
fn a_file_outside_the_workspace_is_shown_in_full() {
    assert_eq!(
        shown("/etc/passwd", TargetKind::ExistingPath),
        "/etc/passwd",
        "the whole point of the path is that it is not where the others are"
    );
}

#[test]
fn the_workspace_itself_is_shown_as_a_directory_rather_than_as_nothing() {
    assert_eq!(shown("/w", TargetKind::ExistingPath), ".");
}

#[test]
fn a_directory_that_merely_starts_with_the_workspace_name_is_shown_in_full() {
    assert_eq!(
        shown("/workspace-other/a.rs", TargetKind::ExistingPath),
        "/workspace-other/a.rs"
    );
}

#[test]
fn a_command_is_shown_by_where_it_runs_and_what_it_runs() {
    assert_eq!(shown("/w/src::cargo test", TargetKind::CommandCwd), "src::cargo test");
    assert_eq!(shown("/w::cargo test", TargetKind::CommandCwd), ".::cargo test");
}

#[test]
fn a_command_run_outside_the_workspace_still_says_so() {
    assert_eq!(shown("/etc::ls", TargetKind::CommandCwd), "/etc::ls");
}

#[test]
fn a_target_that_is_not_a_path_is_shown_as_it_stands() {
    assert_eq!(shown("domain:example.com", TargetKind::Url), "domain:example.com");
    assert_eq!(shown("todo_write", TargetKind::None), "todo_write");
}

#[test]
fn a_path_declared_as_no_target_at_all_is_shown_rather_than_relativized() {
    assert_eq!(shown("/w/src/old.rs", TargetKind::None), "/w/src/old.rs");
}

#[test]
fn a_command_stored_under_a_chosen_shell_is_shown_as_the_command_itself() {
    let identity = trogonai_harness_contracts::CommandEnvironment::shell(
        trogonai_harness_contracts::ShellProfile::Clean,
        "/opt/bin::zsh",
    )
    .permission_identity("printf 'a::b'");
    assert_eq!(
        TargetDisplay::command(&root(), &format!("/w::{identity}")).as_str(),
        ".::printf 'a::b'"
    );
}

#[test]
fn a_command_target_missing_its_separator_is_shown_rather_than_guessed_at() {
    assert_eq!(shown("cargo test", TargetKind::CommandCwd), "cargo test");
}

#[test]
fn the_first_two_choices_are_the_only_ones_that_allow_anything() {
    assert_eq!(PromptAnswer::from_index(0), PromptAnswer::Once);
    assert_eq!(PromptAnswer::from_index(1), PromptAnswer::Always);
    for index in 2..=u8::MAX {
        assert_eq!(
            PromptAnswer::from_index(index),
            PromptAnswer::Deny,
            "index {index} approved a call nobody has a button for"
        );
    }
}

#[test]
fn only_the_remembered_answer_is_worth_storing() {
    assert!(PromptAnswer::Always.is_remembered());
    assert!(!PromptAnswer::Once.is_remembered());
    assert!(!PromptAnswer::Deny.is_remembered());
    assert!(PromptAnswer::Deny.is_denied());
}
