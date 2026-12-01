use super::*;
use crate::attention::WriteLease;
use crate::authority::AllowedControls;
use crate::checkpoint::ScreenRecovery;
use crate::checkpoint::ScreenUnavailableReason;
use crate::cursor::RawCursor;
use crate::lifecycle::Action;
use crate::request::{ListFilters, StartRequest, StartWait};
use crate::result::{
    ActionResult, InspectResult, ListResult, OutputPosition, ReturnOutcome, StartResult, StructuredError,
    StructuredErrorCode,
};
use crate::shell::{PersistenceLevel, ShellSpec};
use crate::text::AbsolutePath;
use std::num::NonZeroU64;

fn facts(id: &str, lifecycle: Lifecycle, attention: AttentionState) -> SessionFacts {
    let cursor = RawCursor::new(NonZeroU64::new(1).expect("a segment past zero"), 0);
    SessionFacts {
        session_id: SessionId::new(id).expect("a session name"),
        lifecycle,
        attention,
        backend: Backend::Native,
        persistence: PersistenceLevel::Durable,
        output: OutputPosition::new(
            cursor,
            None,
            None,
            ScreenRecovery::Unavailable(ScreenUnavailableReason::Missing),
        )
        .expect("a session that has written nothing"),
        model_managed: true,
        timed_out: false,
        next_actions: AllowedControls::READ
            .with(AllowedControls::SCREEN)
            .with(AllowedControls::INSPECT)
            .with(AllowedControls::LIST),
    }
}

fn idle(id: &str, lifecycle: Lifecycle) -> SessionFacts {
    facts(id, lifecycle, AttentionState::idle())
}

fn watched(id: &str, attention: Attention, lease: WriteLease) -> SessionFacts {
    facts(
        id,
        Lifecycle::Running,
        AttentionState::new(attention, lease).expect("a lease that matches who is watching"),
    )
}

fn listing(sessions: Vec<SessionFacts>) -> ActionOutcome {
    ActionOutcome::Success(ActionResult::List(
        ListResult::new(sessions).expect("a listing a frame carries"),
    ))
}

fn row(facts: &SessionFacts, label: RowLabel) -> Row {
    Row {
        session_id: facts.session_id.clone(),
        label,
        lifecycle: facts.lifecycle,
        attention: facts.attention,
        backend: facts.backend,
    }
}

fn start(command: Option<&str>) -> ActionRequest {
    let target = command.map_or(StartTarget::Shell { wait: None }, |command| StartTarget::Command {
        command: CommandText::new(command).expect("a command"),
        wait: StartWait::Started,
    });
    ActionRequest::Start(Box::new(
        StartRequest::new(
            AbsolutePath::new("/work").expect("a place to run"),
            target,
            ShellSpec::UserLogin,
            Backend::Native,
            None,
            None,
            None,
        )
        .expect("a start that asks for no persistence"),
    ))
}

fn started(facts: SessionFacts) -> ActionOutcome {
    ActionOutcome::Success(ActionResult::Start(Box::new(StartResult {
        session: facts,
        outcome: ReturnOutcome::Started,
    })))
}

fn read_of(facts: SessionFacts, command: Option<&str>) -> ActionOutcome {
    ActionOutcome::Success(ActionResult::Inspect(Box::new(InspectResult {
        session: facts,
        shell: ShellPath::new("/bin/sh").expect("a shell that lives somewhere"),
        cwd: crate::text::AuthorityText::new("/work").expect("a place to run"),
        command: command.map(|text| CommandText::new(text).expect("a command")),
    })))
}

#[test]
fn only_a_running_session_nobody_is_watching_counts_as_running_in_the_background() {
    let rows = vec![
        row(&idle("a", Lifecycle::Running), RowLabel::Session),
        row(
            &watched("b", Attention::AgentWait, WriteLease::Agent),
            RowLabel::Session,
        ),
        row(&idle("c", Lifecycle::Exited), RowLabel::Session),
        row(
            &watched("d", Attention::UserTakeover, WriteLease::Human),
            RowLabel::Session,
        ),
        row(&idle("e", Lifecycle::Starting), RowLabel::Session),
        row(&idle("f", Lifecycle::Closed), RowLabel::Session),
    ];
    let status = background_status(&rows);
    assert_eq!(status.count, 1);
    assert!(status.running());
    assert!(!background_status(&[]).running());
}

#[test]
fn a_narrowed_listing_updates_the_sessions_it_names_and_forgets_none_of_the_others() {
    let mut projection = Projection::default();
    projection.observe(
        &ActionRequest::List(ListFilters::default()),
        &listing(vec![
            idle("terminal-a", Lifecycle::Running),
            idle("terminal-b", Lifecycle::Starting),
        ]),
    );

    projection.observe(
        &ActionRequest::List(ListFilters {
            lifecycle: Some(Lifecycle::Running),
            ..ListFilters::default()
        }),
        &listing(vec![idle("terminal-b", Lifecycle::Running)]),
    );

    let rows = projection.rows();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].lifecycle, Lifecycle::Running);
}

#[test]
fn an_unnarrowed_listing_is_the_whole_catalogue_and_replaces_what_is_here() {
    let mut projection = Projection::default();
    projection.observe(&start(Some("cargo test")), &started(idle("a", Lifecycle::Running)));
    projection.observe(
        &ActionRequest::List(ListFilters::default()),
        &listing(vec![idle("a", Lifecycle::Exited)]),
    );

    let rows = projection.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].lifecycle, Lifecycle::Exited);
    assert_eq!(rows[0].label(), "cargo test", "a name outlives a listing");
}

#[test]
fn a_session_goes_by_its_command_then_its_shell_and_otherwise_by_its_own_name() {
    let mut projection = Projection::default();
    projection.observe(&start(None), &started(idle("a", Lifecycle::Running)));
    assert_eq!(projection.rows()[0].label(), "interactive shell");

    projection.observe(
        &ActionRequest::List(ListFilters::default()),
        &read_of(idle("a", Lifecycle::Running), None),
    );
    assert_eq!(projection.rows()[0].label(), "/bin/sh");

    projection.observe(
        &ActionRequest::List(ListFilters::default()),
        &read_of(idle("a", Lifecycle::Running), Some("cargo test")),
    );
    assert_eq!(projection.rows()[0].label(), "cargo test");
}

#[test]
fn a_refusal_says_nothing_about_any_session_and_clearing_says_whether_there_was_anything() {
    let mut projection = Projection::default();
    assert!(!projection.clear());

    projection.observe(&start(None), &started(idle("a", Lifecycle::Running)));
    projection.observe(
        &start(None),
        &ActionOutcome::Failure(StructuredError {
            action: Action::Start,
            code: StructuredErrorCode::InvalidRequest,
            session_id: None,
            retryable: false,
        }),
    );
    assert_eq!(projection.rows().len(), 1);
    assert_eq!(projection.rows()[0].lifecycle, Lifecycle::Running);

    assert!(projection.clear());
    assert!(projection.rows().is_empty());
}
