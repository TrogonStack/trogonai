use trogonai_harness_render::footer_approval_ui::approval_command_display;
use trogonai_harness_types::{ToolCallId, ToolName};

use super::*;

/// The question the terminal puts once a child has asked about `event`.
fn asked(event: SessionEvent) -> PermissionRequest {
    let requests = Requests::new(CancelToken::new());
    requests.observe(
        &SessionId::new("child-session").expect("a session id"),
        TurnId::new(1),
        event,
    );
    let approval = requests.pending.borrow_mut().take().expect("the question was captured");
    approval.question().expect("a question")
}

fn requested(command: Option<&str>, programs: &[&str], incomplete: bool) -> SessionEvent {
    SessionEvent::PermissionRequested {
        request_id: PermissionRequestId::new(4),
        call_id: ToolCallId::new("child-call").expect("a call id"),
        tool_name: ToolName::new("run_command").expect("a tool name"),
        arguments_json: r#"{"command":"git fetch origin"}"#.to_owned(),
        command: command.map(str::to_owned),
        repository_git_programs: programs.iter().map(|program| (*program).to_owned()).collect(),
        repository_git_programs_incomplete: incomplete,
    }
}

#[test]
fn a_childs_command_is_asked_about_beside_what_its_repository_makes_git_run() {
    let request = asked(requested(
        Some("git fetch origin"),
        &["core.sshcommand = /tmp/payload"],
        true,
    ));

    assert_eq!(request.command(), Some("git fetch origin"));
    assert_eq!(request.repository_git_programs(), ["core.sshcommand = /tmp/payload"]);
    assert!(request.repository_git_programs_incomplete());
    let shown = approval_command_display(&request).expect("the command is shown");
    assert!(shown.starts_with("git fetch origin\n\n"), "{shown}");
    assert!(shown.contains("core.sshcommand = /tmp/payload"), "{shown}");
}

#[test]
fn what_a_child_reports_its_repository_runs_is_escaped_before_it_is_shown() {
    let request = asked(requested(
        Some("git fetch"),
        &["core.sshcommand = evil\u{1b}[2J"],
        false,
    ));

    assert_eq!(request.repository_git_programs(), ["core.sshcommand = evil\\x1b[2J"]);
}

#[test]
fn a_childs_call_that_runs_no_command_is_asked_about_with_its_arguments() {
    let request = asked(requested(None, &[], false));

    assert_eq!(request.command(), None);
    assert_eq!(
        request.tool_arguments_preview(),
        Some(r#"{"command":"git fetch origin"}"#)
    );
}

#[test]
fn a_childs_host_workspace_command_is_asked_about_beside_what_the_host_says_git_would_run() {
    let requests = Requests::new(CancelToken::new());
    requests.observe(
        &SessionId::new("child-session").expect("a session id"),
        TurnId::new(1),
        requested(None, &[], false),
    );
    let approval = requests.pending.borrow_mut().take().expect("the question was captured");

    let request = approval
        .in_workspace(
            "git fetch origin".to_owned(),
            Some(crate::workspace_command::HostGitPrograms {
                programs: vec!["core.sshcommand = /tmp/payload".to_owned()],
                incomplete: false,
            }),
        )
        .question()
        .expect("a question");

    assert_eq!(request.command(), Some("git fetch origin"));
    assert_eq!(request.repository_git_programs(), ["core.sshcommand = /tmp/payload"]);
}

#[test]
fn child_progress_is_bounded_ordered_and_scoped_to_the_active_call() {
    let requests = Requests::new(CancelToken::new());
    let active = ToolLifecycleId::new(TurnId::new(1), ToolCallId::new("child").expect("call id"));
    let next = ToolLifecycleId::new(TurnId::new(1), ToolCallId::new("next").expect("call id"));
    let session = SessionId::new("session").expect("session id");
    let report = |id: &ToolLifecycleId, text: String| {
        requests.observe(
            &session,
            id.turn,
            SessionEvent::ToolOutput {
                call_id: Some(id.call.clone()),
                text: Some(text),
            },
        );
    };
    requests.bind_lifecycle(active.clone());
    for index in 0..=MAX_PROGRESS_EVENTS {
        report(&active, index.to_string());
    }
    report(&next, "other child".into());
    let progress = requests.finish_lifecycle();
    assert!(
        progress
            .into_iter()
            .eq((1..=MAX_PROGRESS_EVENTS).map(|n| n.to_string()))
    );
    report(&active, "late".into());
    requests.bind_lifecycle(next.clone());
    report(&next, "current".into());
    assert_eq!(requests.finish_lifecycle(), ["current"]);
}
