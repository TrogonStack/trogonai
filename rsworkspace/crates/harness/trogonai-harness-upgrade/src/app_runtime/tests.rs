use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TestError {
    InvalidSessionFormat,
    SessionPersistenceUnavailable,
    NameTooLong,
    NoticeWriteFailed,
}

impl UpgradeActionError for TestError {
    fn error_name(&self) -> &'static str {
        match self {
            Self::InvalidSessionFormat => "InvalidSessionFormat",
            Self::SessionPersistenceUnavailable => "SessionPersistenceUnavailable",
            Self::NameTooLong => "NameTooLong",
            Self::NoticeWriteFailed => "NoticeWriteFailed",
        }
    }
}

struct CountingExecutable {
    path: Result<PathBuf, ExecutablePathError>,
    calls: AtomicUsize,
}

impl CountingExecutable {
    fn at(path: impl Into<PathBuf>) -> Self {
        Self {
            path: Ok(path.into()),
            calls: AtomicUsize::new(0),
        }
    }

    fn unavailable() -> Self {
        Self {
            path: Err(ExecutablePathError::NotFound),
            calls: AtomicUsize::new(0),
        }
    }
}

impl RunningExecutable for CountingExecutable {
    fn reported_path(&self) -> Result<PathBuf, ExecutablePathError> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.path.clone()
    }
}

struct TestApp {
    enabled: bool,
    state: State,
    render_dirty: Cell<bool>,
    readiness: UpgradeReadiness,
    prepare_error: Option<TestError>,
    relaunch_error: Option<TestError>,
    notice_error: Option<TestError>,
    notices: Vec<SemanticNotice>,
    footer_requests: usize,
    prepare_count: usize,
    relaunch_path: Option<PathBuf>,
    resume_handoff_count: usize,
    exit_requested: bool,
}

impl Default for TestApp {
    fn default() -> Self {
        Self {
            enabled: true,
            state: State::Idle,
            render_dirty: Cell::new(false),
            readiness: UpgradeReadiness::default(),
            prepare_error: None,
            relaunch_error: None,
            notice_error: None,
            notices: Vec::new(),
            footer_requests: 0,
            prepare_count: 0,
            relaunch_path: None,
            resume_handoff_count: 0,
            exit_requested: false,
        }
    }
}

impl AppUpgradeRuntime for TestApp {
    type Error = TestError;

    fn auto_upgrade_enabled(&self) -> bool {
        self.enabled
    }

    fn upgrade_state(&self) -> State {
        self.state
    }

    fn take_upgrade_render_dirty(&self) -> bool {
        self.render_dirty.replace(false)
    }

    fn upgrade_readiness(&self) -> UpgradeReadiness {
        self.readiness
    }

    fn prepare_resume_handoff(&mut self) -> Result<(), Self::Error> {
        self.prepare_count += 1;
        self.prepare_error.map_or(Ok(()), Err)
    }

    fn request_upgrade_relaunch(&mut self, path: &Path) -> Result<(), Self::Error> {
        if let Some(error) = self.relaunch_error {
            return Err(error);
        }
        self.relaunch_path = Some(path.to_path_buf());
        Ok(())
    }

    fn request_upgrade_resume_handoff(&mut self) {
        self.resume_handoff_count += 1;
    }

    fn write_upgrade_notice(&mut self, notice: SemanticNotice) -> Result<(), Self::Error> {
        if let Some(error) = self.notice_error {
            return Err(error);
        }
        self.notices.push(notice);
        Ok(())
    }

    fn request_footer_render(&mut self) {
        self.footer_requests += 1;
    }

    fn request_exit(&mut self) {
        self.exit_requested = true;
    }
}

fn ready_app() -> TestApp {
    TestApp {
        state: State::Ready,
        ..TestApp::default()
    }
}

fn only_notice(app: &TestApp) -> &SemanticNotice {
    assert_eq!(app.notices.len(), 1);
    &app.notices[0]
}

#[test]
fn a_ready_upgrade_prepares_resume_then_requests_relaunch_and_exit() {
    let mut app = ready_app();
    let executable = CountingExecutable::at("/tmp/trogonai-upgraded");

    let outcome = apply_ready_upgrade(&mut app, &executable).expect("apply succeeds");

    assert_eq!(outcome, ApplyOutcome::RelaunchRequested);
    assert_eq!(app.prepare_count, 1);
    assert_eq!(executable.calls.load(Ordering::Relaxed), 1);
    assert_eq!(app.relaunch_path.as_deref(), Some(Path::new("/tmp/trogonai-upgraded")));
    assert_eq!(app.resume_handoff_count, 1);
    assert!(app.exit_requested);
    assert!(app.notices.is_empty());
}

#[test]
fn an_unavailable_executable_keeps_the_app_running_and_explains_manual_recovery() {
    let mut app = ready_app();
    let executable = CountingExecutable::unavailable();

    let outcome = apply_ready_upgrade(&mut app, &executable).expect("fault becomes a notice");

    assert_eq!(outcome, ApplyOutcome::Unavailable);
    assert_eq!(app.prepare_count, 1);
    assert!(app.relaunch_path.is_none());
    assert_eq!(app.resume_handoff_count, 0);
    assert!(!app.exit_requested);
    assert_eq!(only_notice(&app).tone, NoticeTone::Error);
    assert!(
        only_notice(&app)
            .body
            .contains("executable path could not be resolved: SelfExeNotFound; restart trogonai manually")
    );
}

#[test]
fn an_overlong_executable_path_uses_the_contract_error_name() {
    let mut app = ready_app();
    let executable = CountingExecutable {
        path: Err(ExecutablePathError::TooLong),
        calls: AtomicUsize::new(0),
    };

    let outcome = apply_ready_upgrade(&mut app, &executable).expect("fault becomes a notice");

    assert_eq!(outcome, ApplyOutcome::Unavailable);
    assert!(
        only_notice(&app)
            .body
            .contains("executable path could not be resolved: PathTooLong; restart trogonai manually")
    );
}

#[test]
fn failed_relaunch_preparation_keeps_the_app_running() {
    let mut app = ready_app();
    app.relaunch_error = Some(TestError::NameTooLong);
    let executable = CountingExecutable::at("/tmp/trogonai-upgraded");

    let outcome = apply_ready_upgrade(&mut app, &executable).expect("fault becomes a notice");

    assert_eq!(outcome, ApplyOutcome::Unavailable);
    assert_eq!(app.resume_handoff_count, 0);
    assert!(!app.exit_requested);
    assert!(
        only_notice(&app)
            .body
            .contains("relaunch could not be prepared: NameTooLong; restart trogonai manually")
    );
}

#[test]
fn an_invalid_resume_boundary_stops_before_executable_lookup() {
    let mut app = ready_app();
    app.prepare_error = Some(TestError::InvalidSessionFormat);
    let executable = CountingExecutable::at("/tmp/trogonai-upgraded");

    let outcome = apply_ready_upgrade(&mut app, &executable).expect("fault becomes a notice");

    assert_eq!(outcome, ApplyOutcome::Unavailable);
    assert_eq!(app.prepare_count, 1);
    assert_eq!(executable.calls.load(Ordering::Relaxed), 0);
    assert_eq!(app.resume_handoff_count, 0);
    assert!(!app.exit_requested);
    assert!(
        only_notice(&app)
            .body
            .contains("not safely resumable: InvalidSessionFormat; run `trogonai-agent doctor` for recovery guidance")
    );
}

#[test]
fn a_missing_persisted_session_stops_before_executable_lookup() {
    let mut app = ready_app();
    app.prepare_error = Some(TestError::SessionPersistenceUnavailable);
    let executable = CountingExecutable::at("/tmp/trogonai-upgraded");

    let outcome = apply_ready_upgrade(&mut app, &executable).expect("fault becomes a notice");

    assert_eq!(outcome, ApplyOutcome::Unavailable);
    assert_eq!(executable.calls.load(Ordering::Relaxed), 0);
    assert!(only_notice(&app).body.contains("SessionPersistenceUnavailable"));
}

#[test]
fn a_dirty_upgrade_requests_one_footer_render_when_enabled() {
    let mut app = TestApp::default();
    app.render_dirty.set(true);

    collect_upgrade_facts(&mut app);
    collect_upgrade_facts(&mut app);

    assert_eq!(app.footer_requests, 1);
}

#[test]
fn a_disabled_upgrade_does_not_consume_or_render_dirty_state() {
    let mut app = TestApp {
        enabled: false,
        ..TestApp::default()
    };
    app.render_dirty.set(true);

    collect_upgrade_facts(&mut app);

    assert_eq!(app.footer_requests, 0);
    assert!(app.render_dirty.get());
}

#[test]
fn an_upgrade_that_is_not_ready_does_not_touch_resume_or_the_executable() {
    let mut app = TestApp::default();
    let executable = CountingExecutable::at("/tmp/trogonai-upgraded");

    let outcome = apply_ready_upgrade(&mut app, &executable).expect("notice is written");

    assert_eq!(outcome, ApplyOutcome::NotReady);
    assert_eq!(app.prepare_count, 0);
    assert_eq!(executable.calls.load(Ordering::Relaxed), 0);
    assert_eq!(only_notice(&app).tone, NoticeTone::Neutral);
    assert_eq!(only_notice(&app).body, "no installed upgrade is ready");
    assert_eq!(app.footer_requests, 1);
}

#[test]
fn a_disabled_upgrade_reports_disabled_after_interactive_guards() {
    let mut app = TestApp {
        enabled: false,
        state: State::Ready,
        ..TestApp::default()
    };
    let executable = CountingExecutable::at("/tmp/trogonai-upgraded");

    let outcome = apply_ready_upgrade(&mut app, &executable).expect("notice is written");

    assert_eq!(outcome, ApplyOutcome::NotReady);
    assert_eq!(only_notice(&app).body, "auto-upgrade is disabled");
}

#[test]
fn every_busy_interactive_state_has_the_contract_notice() {
    let cases = [
        (
            UpgradeReadiness {
                response_active: true,
                ..UpgradeReadiness::default()
            },
            "upgrade is unavailable until the response finishes",
        ),
        (
            UpgradeReadiness {
                queued_prompt_count: 1,
                ..UpgradeReadiness::default()
            },
            "upgrade is unavailable while prompts are queued",
        ),
        (
            UpgradeReadiness {
                question_open: true,
                ..UpgradeReadiness::default()
            },
            "upgrade is unavailable while a question is open",
        ),
        (
            UpgradeReadiness {
                approval_open: true,
                ..UpgradeReadiness::default()
            },
            "upgrade is unavailable while an approval is open",
        ),
        (
            UpgradeReadiness {
                api_key_entry_active: true,
                ..UpgradeReadiness::default()
            },
            "upgrade is unavailable during API key entry",
        ),
        (
            UpgradeReadiness {
                subagent_view_active: true,
                ..UpgradeReadiness::default()
            },
            "close the subagent view before upgrading",
        ),
        (
            UpgradeReadiness {
                session_picker_active: true,
                ..UpgradeReadiness::default()
            },
            "close the session picker before upgrading",
        ),
        (
            UpgradeReadiness {
                transcript_view_active: true,
                ..UpgradeReadiness::default()
            },
            "close the transcript view before upgrading",
        ),
        (
            UpgradeReadiness {
                paste_active: true,
                ..UpgradeReadiness::default()
            },
            "finish the paste before upgrading",
        ),
        (
            UpgradeReadiness {
                prompt_present: true,
                ..UpgradeReadiness::default()
            },
            "submit or clear the current prompt before upgrading",
        ),
        (
            UpgradeReadiness {
                pending_image_count: 1,
                ..UpgradeReadiness::default()
            },
            "submit or clear pending images before upgrading",
        ),
        (
            UpgradeReadiness {
                terminal_action_pending: true,
                ..UpgradeReadiness::default()
            },
            "finish the key sequence before upgrading",
        ),
    ];

    for (readiness, expected) in cases {
        let mut app = TestApp {
            state: State::Ready,
            readiness,
            ..TestApp::default()
        };
        let executable = CountingExecutable::at("/tmp/trogonai-upgraded");

        let outcome = apply_ready_upgrade(&mut app, &executable).expect("notice is written");

        assert_eq!(outcome, ApplyOutcome::Unavailable, "{expected}");
        assert_eq!(only_notice(&app).body, expected);
        assert_eq!(only_notice(&app).tone, NoticeTone::Neutral);
        assert_eq!(app.prepare_count, 0);
        assert_eq!(executable.calls.load(Ordering::Relaxed), 0);
    }
}

#[test]
fn busy_state_guard_order_matches_the_contract() {
    let readiness = UpgradeReadiness {
        response_active: true,
        queued_prompt_count: 1,
        question_open: true,
        approval_open: true,
        api_key_entry_active: true,
        subagent_view_active: true,
        session_picker_active: true,
        transcript_view_active: true,
        paste_active: true,
        prompt_present: true,
        pending_image_count: 1,
        terminal_action_pending: true,
    };

    assert_eq!(
        readiness.unavailable_notice(),
        Some("upgrade is unavailable until the response finishes")
    );
}

#[test]
fn a_notice_write_failure_is_the_only_apply_error() {
    let mut app = TestApp {
        notice_error: Some(TestError::NoticeWriteFailed),
        ..TestApp::default()
    };
    let executable = CountingExecutable::at("/tmp/trogonai-upgraded");

    assert_eq!(
        apply_ready_upgrade(&mut app, &executable),
        Err(TestError::NoticeWriteFailed)
    );
    assert_eq!(app.footer_requests, 0);
}
