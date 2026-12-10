use trogon_identity_types::SubjectPrincipal;
use trogon_nats::{validate_binding_version, validate_published_subject, validate_subject_pattern};

use super::*;

const SESSION: &str = "8f4c6d4e-2d0f-4b0d-9a1b-6e4df3ef6d01";
const WINDOW: &str = "3173db30-c5f2-4c89-b344-d9a4fd7db621";
const BLOCK: &str = "018f4f2e-6e7a-7f20-a5a1-9db7f0d1b2c3";

fn host() -> HostAlias {
    HostAlias::new("host-a").expect("host alias")
}

fn principal(kind: &str, id: &str) -> SubjectPrincipal {
    SubjectPrincipal::from_tokens(kind, id).expect("principal")
}

fn session() -> SessionKey {
    SessionKey::new(SESSION).expect("session key")
}

fn window() -> WindowKey {
    WindowKey::new(WINDOW).expect("window key")
}

fn block() -> BlockKey {
    BlockKey::new(BLOCK).expect("block key")
}

fn session_target() -> EventTarget {
    EventTarget::Session(session())
}

fn window_target() -> EventTarget {
    EventTarget::Window {
        session: session(),
        window: window(),
    }
}

fn block_target() -> EventTarget {
    EventTarget::Block {
        session: session(),
        block: block(),
    }
}

fn request_fixtures() -> Vec<(RequestSubject, String)> {
    let agent = principal("agent", "build-agent");
    let person = principal("person", "alice");
    let dashboard = principal("person", "dashboard-viewer");
    let host = host();
    vec![
        (
            RequestSubject::new(
                host.clone(),
                agent.clone(),
                SubjectTarget::Host,
                AdapterMethod::ListSessions,
            )
            .expect("list sessions"),
            "rex.v1.host.host-a.requests.agent.build-agent.RexAdapter.ListSessions".to_owned(),
        ),
        (
            RequestSubject::new(
                host.clone(),
                person,
                SubjectTarget::Session(session()),
                AdapterMethod::RenameSession,
            )
            .expect("rename session"),
            format!("rex.v1.host.host-a.requests.person.alice.session.{SESSION}.RexAdapter.RenameSession"),
        ),
        (
            RequestSubject::new(
                host.clone(),
                agent.clone(),
                SubjectTarget::Block(block()),
                AdapterMethod::SendInput,
            )
            .expect("send input"),
            format!("rex.v1.host.host-a.requests.agent.build-agent.block.{BLOCK}.RexAdapter.SendInput"),
        ),
        (
            RequestSubject::new(
                host.clone(),
                agent,
                SubjectTarget::Block(block()),
                AdapterMethod::SendKeys,
            )
            .expect("send keys"),
            format!("rex.v1.host.host-a.requests.agent.build-agent.block.{BLOCK}.RexAdapter.SendKeys"),
        ),
        (
            RequestSubject::new(
                host.clone(),
                dashboard.clone(),
                SubjectTarget::Host,
                AdapterMethod::GetStateSnapshot,
            )
            .expect("host snapshot"),
            "rex.v1.host.host-a.requests.person.dashboard-viewer.RexAdapter.GetStateSnapshot".to_owned(),
        ),
        (
            RequestSubject::new(
                host,
                dashboard,
                SubjectTarget::Session(session()),
                AdapterMethod::GetStateSnapshot,
            )
            .expect("session snapshot"),
            format!(
                "rex.v1.host.host-a.requests.person.dashboard-viewer.session.{SESSION}.RexAdapter.GetStateSnapshot"
            ),
        ),
    ]
}

fn event_fixtures() -> Vec<(EventSubject, String)> {
    let host = host();
    let mut fixtures = Vec::new();
    for (event, terminal) in [
        (EventKind::AdapterStarted, "started"),
        (EventKind::AdapterStateReset, "state_reset"),
        (EventKind::AdapterStopping, "stopping"),
    ] {
        fixtures.push((
            EventSubject::new(host.clone(), EventTarget::Adapter, event).expect("adapter event"),
            format!("rex.v1.host.host-a.events.adapter.{terminal}"),
        ));
    }
    for (event, terminal) in [
        (EventKind::SessionCreated, "created"),
        (EventKind::SessionDestroyed, "destroyed"),
        (EventKind::SessionRenamed, "renamed"),
        (EventKind::SessionViewChanged, "view_changed"),
        (EventKind::SessionResyncRequired, "resync_required"),
    ] {
        fixtures.push((
            EventSubject::new(host.clone(), session_target(), event).expect("session event"),
            format!("rex.v1.host.host-a.events.session.{SESSION}.{terminal}"),
        ));
    }
    for (event, terminal) in [
        (EventKind::WindowCreated, "created"),
        (EventKind::WindowClosed, "closed"),
        (EventKind::WindowRenamed, "renamed"),
        (EventKind::WindowActiveChanged, "active_changed"),
    ] {
        fixtures.push((
            EventSubject::new(host.clone(), window_target(), event).expect("window event"),
            format!("rex.v1.host.host-a.events.session.{SESSION}.window.{WINDOW}.{terminal}"),
        ));
    }
    for (event, terminal) in [
        (EventKind::BlockCreated, "created"),
        (EventKind::BlockClosed, "closed"),
        (EventKind::BlockRenamed, "renamed"),
        (EventKind::BlockCwdChanged, "cwd_changed"),
        (EventKind::ChildExited, "child_exited"),
    ] {
        fixtures.push((
            EventSubject::new(host.clone(), block_target(), event).expect("block event"),
            format!("rex.v1.host.host-a.events.session.{SESSION}.block.{BLOCK}.{terminal}"),
        ));
    }
    for (event, terminal) in [
        (EventKind::ProgramStatusChanged, "program_status.changed"),
        (EventKind::ProgramStatusRemoved, "program_status.removed"),
    ] {
        fixtures.push((
            EventSubject::new(host.clone(), block_target(), event).expect("program status event"),
            format!("rex.v1.host.host-a.events.session.{SESSION}.block.{BLOCK}.{terminal}"),
        ));
    }
    fixtures
}

#[test]
fn request_builders_and_parsers_match_the_contract_fixture_list() {
    for (subject, expected) in request_fixtures() {
        assert_eq!(subject.to_string(), expected);
        assert_eq!(RequestSubject::parse(&expected).expect("parse"), subject);
        assert_eq!(validate_published_subject(&expected), Ok(()), "{expected}");
        assert_eq!(
            validate_binding_version(&expected, SUBJECT_PREFIX),
            Ok(()),
            "{expected}"
        );
    }
}

#[test]
fn event_builders_and_parsers_match_the_contract_fixture_list() {
    let fixtures = event_fixtures();
    assert_eq!(fixtures.len(), EventKind::ALL.len());
    for (subject, expected) in fixtures {
        assert_eq!(subject.to_string(), expected);
        assert_eq!(EventSubject::parse(&expected).expect("parse"), subject);
        assert_eq!(validate_published_subject(&expected), Ok(()), "{expected}");
        assert_eq!(
            validate_binding_version(&expected, SUBJECT_PREFIX),
            Ok(()),
            "{expected}"
        );
    }
}

#[test]
fn signal_builders_and_parsers_match_the_contract_fixture_list() {
    for (kind, expected) in [
        (SignalKind::Heartbeat, "rex.v1.host.host-a.signals.heartbeat"),
        (
            SignalKind::ScreenInvalidated,
            "rex.v1.host.host-a.signals.screen_invalidated",
        ),
    ] {
        let subject = SignalSubject::new(host(), kind);
        assert_eq!(subject.to_string(), expected);
        assert_eq!(SignalSubject::parse(expected).expect("parse"), subject);
        assert_eq!(validate_published_subject(expected), Ok(()), "{expected}");
        assert_eq!(validate_binding_version(expected, SUBJECT_PREFIX), Ok(()), "{expected}");
    }
}

#[test]
fn request_subscription_patterns_match_the_contract() {
    let host = host();
    assert_eq!(
        AdapterMethod::ListSessions.subscription_patterns(&host),
        vec!["rex.v1.host.host-a.requests.*.*.RexAdapter.ListSessions".to_owned()]
    );
    assert_eq!(
        AdapterMethod::ListWindows.subscription_patterns(&host),
        vec!["rex.v1.host.host-a.requests.*.*.session.*.RexAdapter.ListWindows".to_owned()]
    );
    assert_eq!(
        AdapterMethod::CloseWindow.subscription_patterns(&host),
        vec!["rex.v1.host.host-a.requests.*.*.window.*.RexAdapter.CloseWindow".to_owned()]
    );
    assert_eq!(
        AdapterMethod::SendInput.subscription_patterns(&host),
        vec!["rex.v1.host.host-a.requests.*.*.block.*.RexAdapter.SendInput".to_owned()]
    );
    assert_eq!(
        AdapterMethod::GetStateSnapshot.subscription_patterns(&host),
        vec![
            "rex.v1.host.host-a.requests.*.*.RexAdapter.GetStateSnapshot".to_owned(),
            "rex.v1.host.host-a.requests.*.*.session.*.RexAdapter.GetStateSnapshot".to_owned(),
        ]
    );
}

#[test]
fn wildcard_filters_match_the_contract() {
    assert_eq!(request_root_pattern(&host()), "rex.v1.host.host-a.requests.*.*.>");
    assert_eq!(event_filter(&host()), "rex.v1.host.host-a.events.>");
    assert_eq!(EVENT_STREAM_FILTER.as_bytes(), b"rex.v1.host.*.events.>");
    assert_eq!(
        principal_request_filter(&host(), &principal("person", "alice")),
        "rex.v1.host.host-a.requests.person.alice.>"
    );
    assert_eq!(
        inbox_prefix(&principal("agent", "build-agent")),
        "_INBOX.rex.agent.build-agent."
    );
    assert_eq!(validate_subject_pattern("rex.v1.host.*.events.>"), Ok(()));
    assert_eq!(
        validate_subject_pattern("rex.v1.host.*.requests.person.alice.>"),
        Ok(())
    );
}

#[test]
fn every_method_has_a_target_shape_and_a_unique_name() {
    let mut names: Vec<&str> = AdapterMethod::ALL.iter().map(|method| method.as_str()).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), AdapterMethod::ALL.len());
    for method in AdapterMethod::ALL {
        assert_eq!(AdapterMethod::parse(method.as_str()), Ok(method));
    }
}

#[test]
fn every_request_method_round_trips_on_its_declared_target() {
    let host = host();
    let agent = principal("agent", "build-agent");
    let session_target = SubjectTarget::Session(session());
    let window_target = SubjectTarget::Window(window());
    let block_target = SubjectTarget::Block(block());
    let cases = [
        (AdapterMethod::ListSessions, SubjectTarget::Host),
        (AdapterMethod::OpenSession, SubjectTarget::Host),
        (AdapterMethod::GetHostStatus, SubjectTarget::Host),
        (AdapterMethod::GetStateSnapshot, SubjectTarget::Host),
        (AdapterMethod::GetStateSnapshot, session_target.clone()),
        (AdapterMethod::ListWindows, session_target.clone()),
        (AdapterMethod::ListBlocks, session_target.clone()),
        (AdapterMethod::OpenWindow, session_target.clone()),
        (AdapterMethod::OpenPane, session_target.clone()),
        (AdapterMethod::CloseSession, session_target.clone()),
        (AdapterMethod::RenameSession, session_target),
        (AdapterMethod::CloseWindow, window_target.clone()),
        (AdapterMethod::RenameWindow, window_target),
        (AdapterMethod::CloseBlock, block_target.clone()),
        (AdapterMethod::ReadScreen, block_target.clone()),
        (AdapterMethod::SendInput, block_target.clone()),
        (AdapterMethod::SendKeys, block_target.clone()),
        (AdapterMethod::RenameBlock, block_target.clone()),
        (AdapterMethod::GetProgramStatus, block_target),
    ];
    assert_eq!(cases.len(), 19);
    for (method, target) in cases {
        let subject = RequestSubject::new(host.clone(), agent.clone(), target, method).expect("subject");
        let rendered = subject.to_string();
        assert_eq!(RequestSubject::parse(&rendered).expect("parse"), subject, "{rendered}");
    }
}

#[test]
fn sensitive_methods_are_exactly_input_and_screen_reads() {
    let sensitive: Vec<AdapterMethod> = AdapterMethod::ALL
        .into_iter()
        .filter(|method| method.is_sensitive())
        .collect();
    assert_eq!(
        sensitive,
        vec![
            AdapterMethod::ReadScreen,
            AdapterMethod::SendInput,
            AdapterMethod::SendKeys
        ]
    );
}

#[test]
fn host_alias_rejects_unsafe_tokens() {
    for invalid in ["", "bad.host", "bad*host", "bad>host", "bad host", "h\u{00f8}st"] {
        assert!(HostAlias::new(invalid).is_err(), "{invalid:?} should be rejected");
    }
    let too_long = "a".repeat(MAX_ENTITY_TOKEN_BYTES + 1);
    assert!(matches!(
        HostAlias::new(&too_long),
        Err(SubjectError::TokenTooLong { .. })
    ));
    assert_eq!(HostAlias::new("host-a").expect("valid").as_str(), "host-a");
}

#[test]
fn request_parser_rejects_malformed_principals_and_targets() {
    let valid = request_fixtures()[0].1.clone();
    assert_eq!(RequestSubject::parse(""), Err(SubjectError::Empty));
    assert!(matches!(
        RequestSubject::parse(&valid.replace("RexAdapter.ListSessions", "RexAdapter.Unknown")),
        Err(SubjectError::UnknownMethod(_))
    ));
    assert!(matches!(
        RequestSubject::parse(&valid.replace("agent.build-agent", "user.alice")),
        Err(SubjectError::Principal(_))
    ));
    assert!(matches!(
        RequestSubject::parse(&valid.replace("agent.build-agent", "agent.~bad")),
        Err(SubjectError::Principal(_))
    ));
    assert!(matches!(
        RequestSubject::parse(&valid.replace("requests.agent", "requests.*.agent")),
        Err(SubjectError::Principal(_))
    ));
    assert!(matches!(
        RequestSubject::parse(&valid.replacen("rex", "other", 1)),
        Err(SubjectError::UnexpectedToken { .. })
    ));
    assert!(matches!(
        RequestSubject::parse(&valid.replacen("v1", "v2", 1)),
        Err(SubjectError::UnexpectedToken { .. })
    ));
    assert!(matches!(
        RequestSubject::parse(&format!("{valid}.extra")),
        Err(SubjectError::UnexpectedToken { .. })
    ));
}

#[test]
fn request_builder_rejects_a_method_on_the_wrong_target() {
    let agent = principal("agent", "build-agent");
    assert!(matches!(
        RequestSubject::new(
            host(),
            agent.clone(),
            SubjectTarget::Session(session()),
            AdapterMethod::ListSessions,
        ),
        Err(SubjectError::TargetNotAllowed {
            method: AdapterMethod::ListSessions,
            target: TargetKind::Session,
        })
    ));
    assert!(matches!(
        RequestSubject::new(host(), agent, SubjectTarget::Host, AdapterMethod::ListWindows,),
        Err(SubjectError::TargetNotAllowed {
            method: AdapterMethod::ListWindows,
            target: TargetKind::Host,
        })
    ));
}

#[test]
fn event_builder_and_parser_reject_unknown_or_wrong_targets() {
    assert!(matches!(
        EventSubject::new(host(), session_target(), EventKind::WindowCreated),
        Err(SubjectError::EventTargetNotAllowed {
            event: EventKind::WindowCreated,
            target: EventTargetKind::Session,
        })
    ));
    assert!(matches!(
        EventSubject::parse("rex.v1.host.host-a.events.adapter.unknown"),
        Err(SubjectError::UnknownEvent { .. })
    ));
    assert!(matches!(
        EventSubject::parse("rex.v1.host.host-a.events.session.abc.program_status.changed"),
        Err(SubjectError::UnexpectedToken { .. })
    ));
}

#[test]
fn signal_parser_rejects_unknown_signals_and_extra_tokens() {
    assert!(matches!(
        SignalSubject::parse("rex.v1.host.host-a.signals.unknown"),
        Err(SubjectError::UnknownSignal(_))
    ));
    assert!(matches!(
        SignalSubject::parse("rex.v1.host.host-a.signals.heartbeat.extra"),
        Err(SubjectError::UnexpectedToken { .. })
    ));
}

#[test]
fn get_state_snapshot_accepts_host_and_session_targets_only() {
    let dashboard = principal("person", "dashboard-viewer");
    assert!(
        RequestSubject::new(
            host(),
            dashboard.clone(),
            SubjectTarget::Host,
            AdapterMethod::GetStateSnapshot
        )
        .is_ok()
    );
    assert!(
        RequestSubject::new(
            host(),
            dashboard.clone(),
            SubjectTarget::Session(session()),
            AdapterMethod::GetStateSnapshot
        )
        .is_ok()
    );
    assert!(
        RequestSubject::new(
            host(),
            dashboard,
            SubjectTarget::Block(block()),
            AdapterMethod::GetStateSnapshot
        )
        .is_err()
    );
}
