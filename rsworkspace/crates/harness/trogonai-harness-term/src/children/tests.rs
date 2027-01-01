use trogonai_harness_render::footer_approval_ui::approval_command_display;
use trogonai_harness_types::{ToolCallId, ToolName};

use super::*;

fn invocation(name: &str) -> Rc<Requests> {
    Rc::new(Requests::new(ToolLifecycleId::new(
        TurnId::new(1),
        ToolCallId::new(name).expect("a call id"),
    )))
}

fn captured(event: SessionEvent) -> Approval {
    let observer = ChildObserver::new(CancelToken::new());
    let requests = invocation("delegate");
    observer
        .drive(&requests, async {
            observer.observe(
                &SessionId::new("child-session").expect("a session id"),
                requests.lifecycle.turn,
                event,
            );
        })
        .now_or_never()
        .expect("synchronous event");
    requests.next().now_or_never().expect("the question was captured")
}

/// The question the terminal puts once a child has asked about `event`.
fn asked(event: SessionEvent) -> PermissionRequest {
    captured(event).question().expect("a question")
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
    let approval = captured(requested(None, &[], false));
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
fn a_finishing_sibling_cannot_take_or_discard_another_childs_approval() {
    let cancel = CancelToken::new();
    let observer = ChildObserver::new(cancel.clone());
    let session = SessionId::new("parent").expect("session id");
    let owner = invocation("delegate");
    let mut execution = std::pin::pin!(observer.drive(&owner, async {
        observer.observe(&session, owner.lifecycle.turn, requested(None, &[], false));
        std::future::pending::<()>().await;
    }));
    assert!(execution.as_mut().now_or_never().is_none());

    // The nested tool ID may also be a sibling's outer call ID.
    let sibling = invocation("child-call");
    observer
        .drive(&sibling, async {})
        .now_or_never()
        .expect("sibling finished");
    assert!(sibling.next().now_or_never().is_none());
    drop(sibling);

    let approval = owner.next().now_or_never().expect("owner can still answer");
    assert_eq!(approval.id.get(), 4);
    assert!(owner.next().now_or_never().is_none());
    assert!(!cancel.is_cancelled());
}

#[test]
fn a_finished_child_does_not_leave_an_approval_for_the_next_call() {
    let observer = ChildObserver::new(CancelToken::new());
    let session = SessionId::new("parent").expect("session id");
    let first = invocation("first");
    observer
        .drive(&first, async {
            observer.observe(&session, first.lifecycle.turn, requested(None, &[], false));
        })
        .now_or_never()
        .expect("first call finished");
    let retired = Rc::downgrade(&first);
    drop(first);
    assert!(retired.upgrade().is_none());

    let next = invocation("next");
    assert!(next.next().now_or_never().is_none());
}

#[test]
fn child_progress_is_bounded_ordered_and_scoped_to_the_active_call() {
    let observer = ChildObserver::new(CancelToken::new());
    let active = invocation("child");
    let next = invocation("next");
    let session = SessionId::new("session").expect("session id");
    let report = |id: &ToolLifecycleId, text: String| {
        observer.observe(
            &session,
            id.turn,
            SessionEvent::ToolOutput {
                call_id: Some(id.call.clone()),
                text: Some(text),
            },
        );
    };
    observer
        .drive(&active, async {
            for index in 0..=MAX_PROGRESS_EVENTS {
                report(&active.lifecycle, index.to_string());
            }
            report(&next.lifecycle, "other child".into());
        })
        .now_or_never()
        .expect("first call finished");
    let progress = active.progress.take();
    assert!(
        progress
            .into_iter()
            .eq((1..=MAX_PROGRESS_EVENTS).map(|n| n.to_string()))
    );
    report(&active.lifecycle, "late".into());
    observer
        .drive(&next, async {
            report(&next.lifecycle, "current".into());
        })
        .now_or_never()
        .expect("second call finished");
    assert_eq!(next.progress.take(), ["current"]);
}
