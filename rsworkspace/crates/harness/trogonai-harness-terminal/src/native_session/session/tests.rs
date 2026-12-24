use std::cell::RefCell;
use std::future::Future;
use std::num::NonZeroU64;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::SystemTime;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::background_process::BackgroundProcessError;
use trogonai_harness_host::memory::{ScriptedTerminalHandle, ScriptedTerminalSessions};
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{Entropy, LineageError, ProcessEntry, ProcessGroupState, ProcessIdentity, SignalError};
use trogonai_harness_session::child_store::{Mode, SessionChildCapability};

use trogonai_harness_types::SessionId;

use crate::attention::ActorRole;
use crate::authority::{AuthorityGeneration, AuthorityGrant, HolderProof, Principal};
use crate::render::Dimensions;
use crate::request::StartPersistence;
use crate::shell::Backend;
use crate::store::Options;
use crate::store::durable_session::CreateInput;
use crate::text::{AbsolutePath, CommandText, ShellPath};
use crate::{AuthorityText, TerminalLifetime, TransportRole};

use super::*;

#[derive(Default)]
struct SilentTracker;

impl WorkTracker for SilentTracker {
    fn update(&self, _live: bool) {}
}

#[derive(Clone, Default)]
struct RecordingTracker {
    live_calls: Rc<RefCell<Vec<bool>>>,
}

impl WorkTracker for RecordingTracker {
    fn update(&self, live: bool) {
        self.live_calls.borrow_mut().push(live);
    }
}

fn session(lifecycle: Lifecycle) -> Session {
    session_with_tracker(lifecycle, SilentTracker)
}

fn session_with_tracker(lifecycle: Lifecycle, tracker: impl WorkTracker + 'static) -> Session {
    Session {
        lifecycle,
        live_counted: false,
        start_failure: None,
        child_pid: None,
        child_token: None,
        tracker: Box::new(tracker),
        output_active: false,
        boundary: BoundaryState::Idle,
        backend_detaching: false,
        durable: a_durable_session(),
        engine: Grid::new(5, 2).expect("a small grid"),
        dimensions: Dimensions::new(2, 5).expect("a small terminal"),
        screen_available: true,
        shell_ready_seen: false,
        tmux_lifecycle_index: 0,
        recovered_start_identity: false,
        tmux_backend: None,
        tmux_capture: None,
        native_handle: None,
        input_quiesced: false,
        term: None,
        close_committed: false,
        close_gate: Default::default(),
        backend_started: false,
        child_released: false,
        command: None,
        command_start_cursor: None,
        startup_match: None,
        startup_match_seen: false,
        last_output_ms: UnixMillis::new(0),
    }
}

struct AlwaysAdmits;

impl ProfileCapacity for AlwaysAdmits {
    fn ensure_profile_capacity<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _additional_bytes: u64,
    ) -> Pin<Box<dyn Future<Output = Result<(), StoreError>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

struct FixedEntropy(u8);

impl Entropy for FixedEntropy {
    fn fill(&self, bytes: &mut [u8]) {
        bytes.fill(self.0);
    }
}

fn writable_capability() -> SessionChildCapability {
    let root = MemoryPrivateDir::new();
    block_on(SessionChildCapability::init(
        Arc::clone(&root) as Arc<dyn PrivateDirHandle>,
        "/home/p/.trogonai-agent/sessions/s1",
        Mode::Writable,
    ))
    .expect("a private directory is one trogonai will keep state in")
}

fn a_grant() -> AuthorityGrant {
    let principal = Principal {
        profile_user: AuthorityText::new("p").expect("well-formed text"),
        durable_session_id: SessionId::new("r-session").expect("a well-formed session id"),
        workspace_root: AuthorityText::new("/workspace").expect("well-formed text"),
        cwd: AuthorityText::new("/workspace").expect("well-formed text"),
        transport_role: TransportRole::Interactive,
        backend: Backend::Native,
        lifetime: TerminalLifetime::Session,
    };
    AuthorityGrant::new(
        principal,
        ActorRole::Human,
        AllowedControls::full(),
        AuthorityGeneration::first(),
        Vec::new(),
    )
    .expect("a well-formed grant")
}

fn create_input() -> CreateInput {
    CreateInput {
        session_id: SessionId::new("r-session").expect("a well-formed session id"),
        host_identity: "host-1".to_string(),
        shell: "/bin/sh".to_string(),
        cwd: "/workspace".to_string(),
        command: None,
        timeout_ms: None,
        backend: Backend::Native,
        dimensions: Dimensions::new(24, 80).expect("a well-formed size"),
        persistence: StartPersistence::new(a_grant(), HolderProof::new([7u8; 32]).expect("nonzero")),
        now_ms: 0,
    }
}

fn a_durable_session() -> DurableSession {
    block_on(DurableSession::create(
        writable_capability(),
        create_input(),
        Options::default(),
        &FixedEntropy(0xab),
        &AlwaysAdmits,
    ))
    .expect("a well-formed session starts")
}

/// A [`Session`] whose recorded shell is one [`shell_invocation::resolve`]
/// actually supports, unlike [`create_input`]'s own `"/bin/sh"`, so
/// [`Session::launch_native`] can be exercised end to end.
fn native_session() -> Session {
    let mut session = session(Lifecycle::Starting);
    session.durable = block_on(DurableSession::create(
        writable_capability(),
        CreateInput {
            shell: "/bin/bash".to_string(),
            ..create_input()
        },
        Options::default(),
        &FixedEntropy(0xab),
        &AlwaysAdmits,
    ))
    .expect("a well-formed session starts");
    session
}

#[test]
fn launch_native_opens_a_terminal_for_a_shell_target_and_stores_the_handle() {
    let mut session = native_session();
    let request = start_request(StartTarget::Shell { wait: None }, ShellSpec::UserLogin, None);
    let terminal_sessions = ScriptedTerminalSessions::new().answering(ScriptedTerminalHandle::new());

    block_on(session.launch_native(&request, TargetOs::Linux, &terminal_sessions))
        .expect("a well-formed shell target launches");

    assert!(session.native_handle.is_some());
    assert!(session.output_active);
    assert!(session.backend_started);
    assert!(session.child_released);
    let opened = terminal_sessions.opened();
    assert_eq!(1, opened.len());
    assert_eq!("/bin/bash", opened[0].command.program);
    assert_eq!(
        TerminalSize::new(session.dimensions.rows(), session.dimensions.columns()),
        opened[0].size
    );
    assert_eq!(
        opened[0].command.env.get("AI_AGENT").map(String::as_str),
        Some("trogonai-agent")
    );
}

#[test]
fn launch_native_execs_a_command_target_directly_against_the_resolved_shell() {
    let mut session = native_session();
    let request = start_request(
        StartTarget::Command {
            command: CommandText::new("echo hi").expect("a well-formed command"),
            wait: StartWait::Started,
        },
        ShellSpec::UserLogin,
        None,
    );
    let terminal_sessions = ScriptedTerminalSessions::new().answering(ScriptedTerminalHandle::new());

    block_on(session.launch_native(&request, TargetOs::Linux, &terminal_sessions))
        .expect("a well-formed command target launches");

    let opened = terminal_sessions.opened();
    assert_eq!(1, opened.len());
    assert_eq!(
        vec![
            "--login".to_string(),
            "-O".to_string(),
            "expand_aliases".to_string(),
            "-c".to_string(),
            "echo hi".to_string()
        ],
        opened[0].command.args
    );
    assert_eq!(
        opened[0].command.env.get("AI_AGENT").map(String::as_str),
        Some("trogonai-agent")
    );
}

/// Pins `Session.launchNative`'s error propagation when the seam itself
/// refuses the launch: no handle is stored, and none of the launch
/// flags this method sets on success are set either.
#[test]
fn launch_native_reports_the_seams_own_refusal_without_marking_the_session_started() {
    let mut session = native_session();
    let request = start_request(StartTarget::Shell { wait: None }, ShellSpec::UserLogin, None);
    let terminal_sessions =
        ScriptedTerminalSessions::new().then_refusing(TerminalSessionError::Refused("no ptys left".to_string()));

    let error = block_on(session.launch_native(&request, TargetOs::Linux, &terminal_sessions))
        .expect_err("the seam's own refusal surfaces");

    assert!(matches!(error, LaunchNativeError::Terminal(_)));
    assert!(session.native_handle.is_none());
    assert!(!session.output_active);
    assert!(!session.backend_started);
    assert!(!session.child_released);
}

fn token(text: &str) -> ProcessInstanceToken {
    text.parse().expect("a well formed token")
}

const RUN_A: &str = "linux:0123456789abcdef0123456789abcdef:7";
const RUN_B: &str = "linux:0123456789abcdef0123456789abcdef:9";

#[test]
fn match_condition_reports_the_outcome_from_term_before_anything_else() {
    let mut session = session(Lifecycle::Running);
    session.term = Some(ExitStatus::Code(0));

    let outcome = block_on(session.match_condition(&ReturnCondition::Exit, UnixMillis::new(0)));

    assert_eq!(Some(ReturnOutcome::Exited(0)), outcome);
}

#[test]
fn match_condition_reports_started_once_the_session_is_running() {
    let mut session = session(Lifecycle::Running);

    let outcome = block_on(session.match_condition(&ReturnCondition::Started, UnixMillis::new(0)));

    assert_eq!(Some(ReturnOutcome::Started), outcome);
}

#[test]
fn match_condition_never_resolves_the_exit_condition_on_its_own() {
    let mut session = session(Lifecycle::Running);

    let outcome = block_on(session.match_condition(&ReturnCondition::Exit, UnixMillis::new(0)));

    assert_eq!(None, outcome);
}

#[test]
fn match_condition_reports_quiet_once_enough_time_passed_without_output() {
    let mut session = session(Lifecycle::Running);
    session.last_output_ms = UnixMillis::new(1_000);
    let quiet_ms = NonZeroU64::new(500).expect("nonzero");

    let outcome = block_on(session.match_condition(&ReturnCondition::Quiet(quiet_ms), UnixMillis::new(1_500)));

    assert_eq!(Some(ReturnOutcome::ConditionMet), outcome);
}

#[test]
fn match_condition_does_not_report_quiet_before_the_threshold() {
    let mut session = session(Lifecycle::Running);
    session.last_output_ms = UnixMillis::new(1_000);
    let quiet_ms = NonZeroU64::new(500).expect("nonzero");

    let outcome = block_on(session.match_condition(&ReturnCondition::Quiet(quiet_ms), UnixMillis::new(1_499)));

    assert_eq!(None, outcome);
}

#[test]
fn match_condition_uses_the_startup_match_seen_flag_for_the_startup_pattern() {
    let mut session = session(Lifecycle::Running);
    session.command = Some("sh".to_string());
    let pattern = MatchPattern::new("ready").expect("a well-formed pattern");
    session.startup_match = Some(pattern.clone());
    session.startup_match_seen = true;

    let outcome = block_on(session.match_condition(&ReturnCondition::Match(pattern), UnixMillis::new(0)));

    assert_eq!(Some(ReturnOutcome::ConditionMet), outcome);
}

#[test]
fn match_condition_searches_durable_output_for_a_pattern_that_is_not_the_startup_match() {
    let mut session = session(Lifecycle::Running);
    block_on(session.durable.append(b"ready\n", UnixMillis::new(0), &AlwaysAdmits)).expect("output appends");
    let pattern = MatchPattern::new("ready").expect("a well-formed pattern");

    let outcome = block_on(session.match_condition(&ReturnCondition::Match(pattern), UnixMillis::new(0)));

    assert_eq!(Some(ReturnOutcome::ConditionMet), outcome);
}

struct FixedTime(SystemTime);

impl Clock for FixedTime {
    fn now(&self) -> SystemTime {
        self.0
    }

    fn elapsed(&self) -> Duration {
        panic!("wait_for's ceiling check reads now(), not elapsed()")
    }
}

struct PanicsOnSleep;

#[async_trait]
impl Timer for PanicsOnSleep {
    async fn sleep(&self, _duration: Duration) {
        panic!("this wait must resolve without ever sleeping")
    }
}

struct AdvancingClock {
    now: Mutex<SystemTime>,
    step: Duration,
}

impl AdvancingClock {
    fn new(start: SystemTime, step: Duration) -> Self {
        Self {
            now: Mutex::new(start),
            step,
        }
    }
}

impl Clock for AdvancingClock {
    fn now(&self) -> SystemTime {
        let mut now = self.now.lock().expect("the test does not poison this lock");
        let current = *now;
        *now += self.step;
        current
    }

    fn elapsed(&self) -> Duration {
        panic!("wait_for's ceiling check reads now(), not elapsed()")
    }
}

struct NoopTimer;

#[async_trait]
impl Timer for NoopTimer {
    async fn sleep(&self, _duration: Duration) {}
}

#[test]
fn wait_for_reaches_a_condition_already_true_without_waiting() {
    let mut session = session(Lifecycle::Running);
    let clock = FixedTime(SystemTime::UNIX_EPOCH);
    let timer = PanicsOnSleep;
    let cancel = CancelToken::new();

    let outcome = block_on(session.wait_for(
        &clock,
        &timer,
        &cancel,
        Duration::from_secs(1),
        &ReturnCondition::Started,
    ));

    assert_eq!(Ok(ReturnOutcome::Started), outcome);
}

#[test]
fn wait_for_checks_cancellation_before_the_condition_it_would_also_satisfy() {
    let mut session = session(Lifecycle::Running);
    let clock = FixedTime(SystemTime::UNIX_EPOCH);
    let timer = PanicsOnSleep;
    let cancel = CancelToken::new();
    cancel.cancel();

    let outcome = block_on(session.wait_for(
        &clock,
        &timer,
        &cancel,
        Duration::from_secs(1),
        &ReturnCondition::Started,
    ));

    assert_eq!(
        Ok(ReturnOutcome::Cancelled),
        outcome,
        "cancellation is checked before the condition, so a wait cancelled \
             on its first look never reports reaching a condition that would \
             also have been true"
    );
}

#[test]
fn wait_for_gives_up_once_the_safety_ceiling_passes() {
    let mut session = session(Lifecycle::Running);
    let clock = AdvancingClock::new(SystemTime::UNIX_EPOCH, Duration::from_millis(10));
    let timer = NoopTimer;
    let cancel = CancelToken::new();

    let outcome = block_on(session.wait_for(
        &clock,
        &timer,
        &cancel,
        Duration::from_millis(5),
        &ReturnCondition::Exit,
    ));

    assert_eq!(Ok(ReturnOutcome::SafetyCeiling), outcome);
}

#[test]
fn wait_for_reports_the_session_lost_once_the_condition_never_holds() {
    let mut session = session(Lifecycle::Lost);
    let clock = FixedTime(SystemTime::UNIX_EPOCH);
    let timer = PanicsOnSleep;
    let cancel = CancelToken::new();

    let outcome = block_on(session.wait_for(&clock, &timer, &cancel, Duration::from_secs(1), &ReturnCondition::Exit));

    assert_eq!(
        Err(SessionLost),
        outcome,
        "a lost session that never satisfies the condition is reported \
             lost before the ceiling is ever consulted"
    );
}

#[test]
fn persist_lost_marks_the_session_lost_with_the_default_failure_code() {
    let mut session = session(Lifecycle::Running);

    block_on(session.persist_lost(UnixMillis::new(0)));

    assert_eq!(Lifecycle::Lost, session.lifecycle);
    assert_eq!(StructuredErrorCode::SessionLost, session.start_failure_code());
}

#[test]
fn persist_lost_keeps_an_already_recorded_failure_code() {
    let mut session = session(Lifecycle::Running);
    session.start_failure = Some(StructuredErrorCode::PtyUnavailable);

    block_on(session.persist_lost(UnixMillis::new(0)));

    assert_eq!(Lifecycle::Lost, session.lifecycle);
    assert_eq!(StructuredErrorCode::PtyUnavailable, session.start_failure_code());
}

#[test]
fn commit_startup_boundary_updates_the_last_output_time_without_a_command() {
    let mut session = session(Lifecycle::Running);

    block_on(session.commit_startup_boundary(UnixMillis::new(42)));

    assert_eq!(UnixMillis::new(42), session.last_output_ms);
    assert_eq!(None, session.command_start_cursor);
}

#[test]
fn commit_startup_boundary_anchors_the_command_start_cursor_once_a_command_is_running() {
    let mut session = session(Lifecycle::Running);
    session.command = Some("sh".to_string());
    session.startup_match_seen = true;
    let expected_cursor = session.durable.output_cursor();

    block_on(session.commit_startup_boundary(UnixMillis::new(42)));

    assert_eq!(UnixMillis::new(42), session.last_output_ms);
    assert_eq!(Some(expected_cursor), session.command_start_cursor);
    assert!(!session.startup_match_seen);
}

#[test]
fn mark_live_reports_once_per_stretch_of_live_work() {
    let tracker = RecordingTracker::default();
    let mut session = session_with_tracker(Lifecycle::Running, tracker.clone());
    session.mark_live();
    session.mark_live();

    assert_eq!(vec![true], *tracker.live_calls.borrow());
}

#[test]
fn mark_not_live_reports_once_per_stretch_of_settling() {
    let tracker = RecordingTracker::default();
    let mut session = session_with_tracker(Lifecycle::Running, tracker.clone());
    session.mark_live();
    session.mark_not_live();
    session.mark_not_live();

    assert_eq!(vec![true, false], *tracker.live_calls.borrow());
}

#[test]
fn start_failure_code_reports_what_was_recorded() {
    let mut session = session(Lifecycle::Starting);
    session.start_failure = Some(StructuredErrorCode::PtyUnavailable);
    assert_eq!(StructuredErrorCode::PtyUnavailable, session.start_failure_code());
}

#[test]
fn start_failure_code_blames_the_host_when_nothing_was_recorded() {
    let session = session(Lifecycle::Starting);
    assert_eq!(StructuredErrorCode::SessionLost, session.start_failure_code());
}

#[test]
fn a_running_session_is_never_recyclable() {
    assert!(!session(Lifecycle::Running).is_recyclable());
}

#[test]
fn a_finished_session_still_counted_as_live_work_is_not_recyclable() {
    let mut session = session(Lifecycle::Exited);
    session.mark_live();
    assert!(!session.is_recyclable());
}

#[test]
fn a_finished_session_with_no_live_work_left_is_recyclable() {
    for lifecycle in [Lifecycle::Exited, Lifecycle::Lost, Lifecycle::Closed] {
        assert!(session(lifecycle).is_recyclable());
    }
}

#[test]
fn signal_target_is_absent_once_the_lifecycle_forbids_signalling() {
    let mut session = session(Lifecycle::Closed);
    session.child_pid = Some(ProcessId::new(1).expect("a positive pid"));
    session.child_token = Some(token(RUN_A));
    assert!(session.signal_target().is_none());
}

#[test]
fn signal_target_is_absent_with_no_child_recorded_yet() {
    assert!(session(Lifecycle::Starting).signal_target().is_none());
}

#[test]
fn signal_target_names_the_recorded_child_while_signalling_is_allowed() {
    let mut session = session(Lifecycle::Running);
    session.child_pid = Some(ProcessId::new(7).expect("a positive pid"));
    session.child_token = Some(token(RUN_A));
    let target = session.signal_target().expect("signalling is allowed");
    assert_eq!(ProcessId::new(7).expect("a positive pid"), target.pid);
    assert_eq!(token(RUN_A), target.token);
}

#[derive(Default)]
struct FakeProcesses {
    capture: Option<Result<ProcessInstanceToken, BackgroundProcessError>>,
}

impl BackgroundProcesses for FakeProcesses {
    fn capture_token(&self, _pid: &str) -> Result<ProcessInstanceToken, BackgroundProcessError> {
        self.capture
            .clone()
            .expect("signal_native must not consult the process table once signal_target refuses")
    }
}

struct FakeLineage {
    signalled: Mutex<Vec<(ProcessId, HostSignal)>>,
    outcome: Result<(), SignalError>,
    group_missing: bool,
}

impl FakeLineage {
    fn new(outcome: Result<(), SignalError>) -> Self {
        Self {
            signalled: Mutex::new(Vec::new()),
            outcome,
            group_missing: false,
        }
    }
}

#[async_trait]
impl ProcessLineage for FakeLineage {
    async fn table(&self) -> Result<Vec<ProcessEntry>, LineageError> {
        Err(LineageError::Unsupported)
    }

    async fn process_group(&self, _pid: ProcessId) -> ProcessGroupState {
        ProcessGroupState::Unavailable
    }

    async fn signal(&self, _pid: ProcessId, _signal: HostSignal) -> Result<(), SignalError> {
        Err(SignalError::Refused(String::from(
            "signal_native sends to the group, not to one process",
        )))
    }

    async fn signal_group(&self, pid: ProcessId, signal: HostSignal) -> Result<(), SignalError> {
        self.signalled
            .lock()
            .expect("the test does not poison this lock")
            .push((pid, signal));
        self.outcome.clone()
    }

    async fn process_group_missing(&self, _pid: ProcessId) -> bool {
        self.group_missing
    }

    fn own_pid(&self) -> Option<ProcessId> {
        None
    }
}

fn matching_session() -> Session {
    let mut session = session(Lifecycle::Running);
    session.child_pid = Some(ProcessId::new(7).expect("a positive pid"));
    session.child_token = Some(token(RUN_A));
    session
}

#[test]
fn signal_native_does_nothing_once_the_lifecycle_forbids_signalling() {
    let mut session = session(Lifecycle::Closed);
    session.child_pid = Some(ProcessId::new(7).expect("a positive pid"));
    session.child_token = Some(token(RUN_A));
    let processes = FakeProcesses::default();
    let lineage = FakeLineage::new(Ok(()));

    let delivered = block_on(session.signal_native(&lineage, &processes, HostSignal::Kill));

    assert!(!delivered);
    assert!(
        lineage
            .signalled
            .lock()
            .expect("the test does not poison this lock")
            .is_empty()
    );
}

#[test]
fn signal_native_does_nothing_once_the_recorded_run_has_been_reused() {
    let session = matching_session();
    let processes = FakeProcesses {
        capture: Some(Ok(token(RUN_B))),
    };
    let lineage = FakeLineage::new(Ok(()));

    let delivered = block_on(session.signal_native(&lineage, &processes, HostSignal::Kill));

    assert!(!delivered);
    assert!(
        lineage
            .signalled
            .lock()
            .expect("the test does not poison this lock")
            .is_empty()
    );
}

#[test]
fn signal_native_signals_the_childs_own_process_group_once_the_run_still_matches() {
    let session = matching_session();
    let processes = FakeProcesses {
        capture: Some(Ok(token(RUN_A))),
    };
    let lineage = FakeLineage::new(Ok(()));

    let delivered = block_on(session.signal_native(&lineage, &processes, HostSignal::Kill));

    assert!(delivered);
    assert_eq!(
        vec![(ProcessId::new(7).expect("a positive pid"), HostSignal::Kill)],
        *lineage.signalled.lock().expect("the test does not poison this lock")
    );
}

#[test]
fn signal_native_reports_the_group_could_not_be_signalled() {
    let session = matching_session();
    let processes = FakeProcesses {
        capture: Some(Ok(token(RUN_A))),
    };
    let lineage = FakeLineage::new(Err(SignalError::Vanished));

    let delivered = block_on(session.signal_native(&lineage, &processes, HostSignal::Kill));

    assert!(!delivered);
}

#[test]
fn signal_process_maps_the_domain_signal_onto_the_host_signal_the_group_receives() {
    let session = matching_session();
    let processes = FakeProcesses {
        capture: Some(Ok(token(RUN_A))),
    };
    let lineage = FakeLineage::new(Ok(()));

    let delivered = block_on(session.signal_process(&lineage, &processes, Signal::Terminate));

    assert!(delivered);
    assert_eq!(
        vec![(ProcessId::new(7).expect("a positive pid"), HostSignal::Terminate)],
        *lineage.signalled.lock().expect("the test does not poison this lock")
    );
}

#[test]
fn every_domain_signal_maps_onto_the_host_signal_of_the_same_name() {
    assert_eq!(HostSignal::Hangup, to_host_signal(Signal::Hangup));
    assert_eq!(HostSignal::Interrupt, to_host_signal(Signal::Interrupt));
    assert_eq!(HostSignal::Quit, to_host_signal(Signal::Quit));
    assert_eq!(HostSignal::Terminate, to_host_signal(Signal::Terminate));
    assert_eq!(HostSignal::Kill, to_host_signal(Signal::Kill));
}

#[derive(Default)]
struct FakeTreeLineage {
    table: Vec<ProcessEntry>,
    unreadable: bool,
    groups: std::collections::HashMap<i32, ProcessGroupState>,
    signalled: Mutex<Vec<(i32, HostSignal)>>,
    group_signalled: Mutex<Vec<(i32, HostSignal)>>,
}

impl FakeTreeLineage {
    fn running(table: Vec<ProcessEntry>) -> Self {
        Self {
            table,
            ..Self::default()
        }
    }

    fn grouped(mut self, pid: i32, state: ProcessGroupState) -> Self {
        self.groups.insert(pid, state);
        self
    }
}

#[async_trait]
impl ProcessLineage for FakeTreeLineage {
    async fn table(&self) -> Result<Vec<ProcessEntry>, LineageError> {
        if self.unreadable {
            return Err(LineageError::Unreadable(String::from("no /proc")));
        }
        Ok(self.table.clone())
    }

    async fn process_group(&self, pid: ProcessId) -> ProcessGroupState {
        self.groups
            .get(&pid.get())
            .copied()
            .unwrap_or(ProcessGroupState::Unavailable)
    }

    async fn signal(&self, pid: ProcessId, signal: HostSignal) -> Result<(), SignalError> {
        self.signalled
            .lock()
            .expect("the test does not poison this lock")
            .push((pid.get(), signal));
        Ok(())
    }

    async fn signal_group(&self, pid: ProcessId, signal: HostSignal) -> Result<(), SignalError> {
        self.group_signalled
            .lock()
            .expect("the test does not poison this lock")
            .push((pid.get(), signal));
        Ok(())
    }

    fn own_pid(&self) -> Option<ProcessId> {
        None
    }
}

fn tree_entry(raw: i32, parent: Option<i32>) -> ProcessEntry {
    ProcessEntry {
        pid: ProcessId::new(raw).expect("a positive pid"),
        parent: parent.map(|p| ProcessId::new(p).expect("a positive pid")),
        identity: ProcessIdentity::StartedAt(u64::try_from(raw).expect("a small test pid")),
        parent_identity: None,
    }
}

#[test]
fn signal_terminal_processes_reports_nothing_without_a_signal_target() {
    let session = session(Lifecycle::Closed);
    let processes = FakeProcesses::default();
    let lineage = FakeTreeLineage::default();

    let outcome = block_on(session.signal_terminal_processes(&lineage, &processes, Signal::Terminate));

    assert_eq!(Ok(None), outcome);
}

#[test]
fn signal_terminal_processes_reports_false_once_the_recorded_run_has_been_reused() {
    let session = matching_session();
    let processes = FakeProcesses {
        capture: Some(Ok(token(RUN_B))),
    };
    let lineage = FakeTreeLineage::default();

    let outcome = block_on(session.signal_terminal_processes(&lineage, &processes, Signal::Terminate));

    assert_eq!(Ok(Some(false)), outcome);
}

#[test]
fn signal_terminal_processes_reports_process_identity_unavailable_once_the_tree_cannot_be_read() {
    let session = matching_session();
    let processes = FakeProcesses {
        capture: Some(Ok(token(RUN_A))),
    };
    let lineage = FakeTreeLineage {
        unreadable: true,
        ..FakeTreeLineage::default()
    };

    let outcome = block_on(session.signal_terminal_processes(&lineage, &processes, Signal::Terminate));

    assert_eq!(Err(ProcessIdentityUnavailable), outcome);
}

#[test]
fn signal_terminal_processes_completes_once_every_descendant_and_the_shell_group_took_the_signal() {
    let session = matching_session();
    let processes = FakeProcesses {
        capture: Some(Ok(token(RUN_A))),
    };
    let lineage = FakeTreeLineage::running(vec![tree_entry(7, None), tree_entry(8, Some(7))])
        .grouped(
            7,
            ProcessGroupState::Found(ProcessGroupId::new(7).expect("a positive group")),
        )
        .grouped(
            8,
            ProcessGroupState::Found(ProcessGroupId::new(50).expect("a positive group")),
        );

    let outcome = block_on(session.signal_terminal_processes(&lineage, &processes, Signal::Terminate));

    assert_eq!(Ok(Some(true)), outcome);
    assert_eq!(
        vec![(8, HostSignal::Terminate)],
        *lineage.signalled.lock().expect("the test does not poison this lock"),
        "the descendant tree signals only what is outside the shell's own group"
    );
    assert_eq!(
        vec![(7, HostSignal::Terminate)],
        *lineage
            .group_signalled
            .lock()
            .expect("the test does not poison this lock"),
        "the shell's own group is signalled separately, through \
             signal_verified_process_group"
    );
}

fn a_signal_target() -> SignalTarget {
    SignalTarget {
        pid: ProcessId::new(7).expect("a positive pid"),
        token: token(RUN_A),
    }
}

#[test]
fn signalling_a_verified_process_group_reports_what_the_host_made_of_it() {
    let session = matching_session();
    let target = a_signal_target();
    let matching = FakeProcesses {
        capture: Some(Ok(token(RUN_A))),
    };

    for (outcome, delivery) in [
        (Ok(()), ProcessGroupDelivery::Delivered),
        (Err(SignalError::Vanished), ProcessGroupDelivery::Missing),
        (
            Err(SignalError::Refused(String::from("not yours"))),
            ProcessGroupDelivery::Failed,
        ),
    ] {
        let lineage = FakeLineage::new(outcome);
        assert_eq!(
            delivery,
            block_on(session.signal_verified_process_group(&lineage, &matching, &target, Signal::Terminate))
        );
    }
}

#[test]
fn a_process_group_whose_run_was_reused_is_missing_only_once_the_group_itself_is_gone() {
    let session = matching_session();
    let target = a_signal_target();
    let reused = FakeProcesses {
        capture: Some(Ok(token(RUN_B))),
    };

    for (group_missing, delivery) in [
        (true, ProcessGroupDelivery::Missing),
        (false, ProcessGroupDelivery::Failed),
    ] {
        let lineage = FakeLineage {
            group_missing,
            ..FakeLineage::new(Ok(()))
        };
        assert_eq!(
            delivery,
            block_on(session.signal_verified_process_group(&lineage, &reused, &target, Signal::Terminate))
        );
        assert!(
            lineage
                .signalled
                .lock()
                .expect("the test does not poison this lock")
                .is_empty(),
            "a run that was reused is never signalled"
        );
    }
}

#[test]
fn only_a_session_still_starting_without_its_terminal_pauses_its_recovered_child() {
    assert!(should_pause_recovered_tmux_process(Lifecycle::Starting, false, true,));
    assert!(!should_pause_recovered_tmux_process(Lifecycle::Running, false, true));
    assert!(!should_pause_recovered_tmux_process(Lifecycle::Starting, true, true));
    assert!(!should_pause_recovered_tmux_process(Lifecycle::Starting, false, false));
}

#[test]
fn signal_terminal_processes_reports_incomplete_once_a_descendants_group_cannot_be_read() {
    let session = matching_session();
    let processes = FakeProcesses {
        capture: Some(Ok(token(RUN_A))),
    };
    let lineage = FakeTreeLineage::running(vec![tree_entry(7, None), tree_entry(8, Some(7))]).grouped(
        7,
        ProcessGroupState::Found(ProcessGroupId::new(7).expect("a positive group")),
    );

    let outcome = block_on(session.signal_terminal_processes(&lineage, &processes, Signal::Terminate));

    assert_eq!(Ok(Some(false)), outcome);
}

struct RefusingProcessSpawn;

#[async_trait]
impl trogonai_harness_host::process::ProcessSpawn for RefusingProcessSpawn {
    async fn run(
        &self,
        _command: trogonai_harness_host::process::Command,
    ) -> Result<trogonai_harness_host::process::ProcessOutput, trogonai_harness_host::process::ProcessError> {
        Err(trogonai_harness_host::process::ProcessError::SpawnFailed(String::from(
            "this fixture never spawns",
        )))
    }
}

struct TmuxBackendFixture {
    files: trogonai_harness_host::memory::MemoryFileSystem,
    private_files: trogonai_harness_host::private_file::MemoryPrivateFiles,
    processes: RefusingProcessSpawn,
    background_processes: trogonai_harness_host::background_process::UnavailableProcesses,
    roots: trogonai_harness_host::private_root::memory::MemoryPrivateRoots,
    listeners: trogonai_harness_host::private_listener::NoPrivateListeners,
    clock: trogonai_harness_host::memory::FixedClock,
    timer: trogonai_harness_host::memory::FixedTimer,
    environment: trogonai_harness_host::NoEnvironment,
    tracer: Arc<trogonai_harness_host::trace::Tracer>,
}

impl TmuxBackendFixture {
    fn new() -> Self {
        let clock = trogonai_harness_host::memory::FixedClock::new();
        let timer = trogonai_harness_host::memory::FixedTimer::on(clock.clone());
        Self {
            files: trogonai_harness_host::memory::MemoryFileSystem::new(),
            private_files: trogonai_harness_host::private_file::MemoryPrivateFiles::new(),
            processes: RefusingProcessSpawn,
            background_processes: trogonai_harness_host::background_process::UnavailableProcesses,
            roots: trogonai_harness_host::private_root::memory::MemoryPrivateRoots::new(),
            listeners: trogonai_harness_host::private_listener::NoPrivateListeners,
            clock,
            timer,
            environment: trogonai_harness_host::NoEnvironment,
            tracer: Arc::new(trogonai_harness_host::trace::Tracer::new(Arc::new(
                trogonai_harness_host::memory::FixedClock::new(),
            ))),
        }
    }

    fn seams(&self) -> TmuxBackendSeams<'_> {
        TmuxBackendSeams {
            files: &self.files,
            private_files: &self.private_files,
            processes: &self.processes,
            background_processes: &self.background_processes,
            roots: &self.roots,
            listeners: &self.listeners,
            clock: &self.clock,
            timer: &self.timer,
            environment: &self.environment,
            tracer: &self.tracer,
        }
    }
}

const TMUX_BACKEND_IDENTITY: &str = "0123456789abcdef0123456789abcdef";

fn a_tmux_backend() -> TmuxBackend {
    TmuxBackend::for_tests(
        String::from(TMUX_BACKEND_IDENTITY),
        String::from("/usr/bin/trogonai"),
        crate::tmux_session::Paths::init("/durable", "/transport", TMUX_BACKEND_IDENTITY)
            .expect("a well-formed backend identity"),
        crate::tmux_session::ManifestWire {
            schema_version: 1,
            backend_identity: String::from(TMUX_BACKEND_IDENTITY),
            session_name: String::from("trogonai-backend-1"),
            pane_id: String::from("%1"),
            pane_pid: String::from("4242"),
            pane_process_token: String::from("macos:0123456789abcdef0123456789abcdef:1700000000:1"),
        },
        false,
    )
}

#[test]
fn release_command_evaluation_does_nothing_once_the_lifecycle_forbids_it() {
    let mut session = session(Lifecycle::Closed);
    session.tmux_backend = Some(a_tmux_backend());
    let fixture = TmuxBackendFixture::new();

    let released = block_on(session.release_command_evaluation(&fixture.seams()));

    assert!(!released);
}

#[test]
fn release_command_evaluation_does_nothing_without_a_tmux_backend() {
    let session = session(Lifecycle::Running);
    let fixture = TmuxBackendFixture::new();

    let released = block_on(session.release_command_evaluation(&fixture.seams()));

    assert!(!released);
}

#[test]
fn release_command_evaluation_releases_a_running_tmux_backends_queued_command() {
    let mut session = session(Lifecycle::Running);
    session.tmux_backend = Some(a_tmux_backend());
    let fixture = TmuxBackendFixture::new();

    let released = block_on(session.release_command_evaluation(&fixture.seams()));

    assert!(released);
}

#[test]
fn shutdown_signals_nothing_once_the_session_is_already_closed() {
    let mut session = matching_session();
    session.lifecycle = Lifecycle::Closed;
    let processes = FakeProcesses {
        capture: Some(Ok(token(RUN_A))),
    };
    let lineage = FakeLineage::new(Ok(()));

    block_on(session.shutdown(&lineage, &processes));

    assert!(
        lineage
            .signalled
            .lock()
            .expect("the test does not poison this lock")
            .is_empty()
    );
}

#[test]
fn shutdown_kills_a_starting_sessions_process_group() {
    let mut session = matching_session();
    session.lifecycle = Lifecycle::Starting;
    let processes = FakeProcesses {
        capture: Some(Ok(token(RUN_A))),
    };
    let lineage = FakeLineage::new(Ok(()));

    block_on(session.shutdown(&lineage, &processes));

    assert_eq!(
        vec![(ProcessId::new(7).expect("a positive pid"), HostSignal::Kill)],
        *lineage.signalled.lock().expect("the test does not poison this lock")
    );
}

#[test]
fn shutdown_kills_a_running_sessions_process_group() {
    let session = matching_session();
    let processes = FakeProcesses {
        capture: Some(Ok(token(RUN_A))),
    };
    let lineage = FakeLineage::new(Ok(()));

    block_on(session.shutdown(&lineage, &processes));

    assert_eq!(
        vec![(ProcessId::new(7).expect("a positive pid"), HostSignal::Kill)],
        *lineage.signalled.lock().expect("the test does not poison this lock")
    );
}

struct SteppingTime {
    elapsed: Mutex<Duration>,
    step: Duration,
}

impl SteppingTime {
    fn new(step: Duration) -> Self {
        Self {
            elapsed: Mutex::new(Duration::ZERO),
            step,
        }
    }
}

impl Clock for SteppingTime {
    fn now(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH
    }

    fn elapsed(&self) -> Duration {
        *self.elapsed.lock().expect("the test does not poison this lock")
    }
}

#[async_trait]
impl Timer for SteppingTime {
    async fn sleep(&self, _duration: Duration) {
        *self.elapsed.lock().expect("the test does not poison this lock") += self.step;
    }
}

struct NeverWaits;

impl Clock for NeverWaits {
    fn now(&self) -> SystemTime {
        panic!("a wait that never sleeps never asks the time either")
    }

    fn elapsed(&self) -> Duration {
        panic!("a wait that never sleeps never asks the time either")
    }
}

#[async_trait]
impl Timer for NeverWaits {
    async fn sleep(&self, _duration: Duration) {
        panic!("this wait must resolve without ever sleeping")
    }
}

#[test]
fn drive_until_reaches_a_condition_already_true_without_waiting() {
    let mut session = session(Lifecycle::Running);
    let clock = NeverWaits;
    let timer = NeverWaits;
    let cancel = CancelToken::new();

    let outcome = block_on(session.drive_until(&clock, &timer, &cancel, None, |_| true));

    assert_eq!(DriveOutcome::Reached, outcome);
}

#[test]
fn drive_until_polls_the_condition_again_after_each_sleep() {
    let mut session = session(Lifecycle::Running);
    let clock = SteppingTime::new(Duration::from_millis(1));
    let timer = SteppingTime::new(Duration::from_millis(1));
    let cancel = CancelToken::new();
    let mut polls_remaining = 3;

    let outcome = block_on(session.drive_until(&clock, &timer, &cancel, None, |_| {
        polls_remaining -= 1;
        polls_remaining == 0
    }));

    assert_eq!(DriveOutcome::Reached, outcome);
}

#[test]
fn drive_until_gives_up_once_the_safety_ceiling_passes() {
    let mut session = session(Lifecycle::Running);
    let clock = SteppingTime::new(Duration::from_millis(10));
    let cancel = CancelToken::new();

    let outcome = block_on(session.drive_until(&clock, &clock, &cancel, Some(Duration::from_millis(5)), |_| false));

    assert_eq!(DriveOutcome::SafetyCeiling, outcome);
}

#[test]
fn drive_until_checks_cancellation_before_the_condition_it_would_also_satisfy() {
    let mut session = session(Lifecycle::Running);
    let clock = NeverWaits;
    let timer = NeverWaits;
    let cancel = CancelToken::new();
    cancel.cancel();

    let outcome = block_on(session.drive_until(&clock, &timer, &cancel, None, |_| true));

    assert_eq!(
        DriveOutcome::Cancelled,
        outcome,
        "cancellation is checked before the condition, so a wait cancelled \
             on its first look never reports reaching a condition that would \
             also have been true"
    );
}

#[test]
fn boundary_state_is_done_only_once_reached() {
    assert!(!BoundaryState::Idle.is_done());
    assert!(!BoundaryState::Requested.is_done());
    assert!(BoundaryState::Reached.is_done());
}

#[test]
fn establish_startup_boundary_refuses_without_waiting_once_output_is_not_active() {
    let mut session = session(Lifecycle::Starting);
    session.output_active = false;
    let clock = NeverWaits;
    let timer = NeverWaits;

    let established = block_on(session.establish_startup_boundary(&clock, &timer));

    assert!(!established);
    assert_eq!(BoundaryState::Idle, session.boundary);
}

#[test]
fn checkpoint_refuses_a_cursor_that_is_not_the_sessions_own_output_cursor() {
    let mut session = session(Lifecycle::Running);
    let wrong_cursor = RawCursor::new(NonZeroU64::new(999).expect("nonzero"), 0);

    let result = block_on(session.checkpoint(wrong_cursor, UnixMillis::new(0), &AlwaysAdmits));

    assert!(matches!(result, Err(SessionCheckpointError::InvalidCheckpoint)));
}

#[test]
fn checkpoint_stores_a_payload_at_the_sessions_output_cursor() {
    let mut session = session(Lifecycle::Running);
    let cursor = session.durable.output_cursor();

    let result = block_on(session.checkpoint(cursor, UnixMillis::new(0), &AlwaysAdmits));

    assert!(result.is_ok());
}

fn a_human_authorization() -> Authorization {
    Authorization {
        actor: ActorRole::Human,
        controls: AllowedControls::full(),
    }
}

#[test]
fn facts_locked_reports_the_durable_sessions_facts_narrowed_by_the_authorization() {
    let session = session(Lifecycle::Running);
    let authorization = a_human_authorization();

    let facts = session.facts_locked(&authorization);

    assert_eq!(session.durable.facts().session_id, facts.session_id);
    assert_eq!(
        projected_facts(session.durable.facts(), &authorization).next_actions,
        facts.next_actions
    );
}

#[test]
fn start_result_pairs_the_sessions_facts_with_the_outcome() {
    let session = session(Lifecycle::Running);
    let authorization = a_human_authorization();

    let result = session.start_result(ReturnOutcome::Started, &authorization);

    assert_eq!(session.facts_locked(&authorization), result.session);
    assert_eq!(ReturnOutcome::Started, result.outcome);
}

#[test]
fn wait_result_pairs_the_sessions_facts_with_the_outcome() {
    let session = session(Lifecycle::Running);
    let authorization = a_human_authorization();

    let result = session.wait_result(ReturnOutcome::ConditionMet, &authorization);

    assert_eq!(session.facts_locked(&authorization), result.session);
    assert_eq!(ReturnOutcome::ConditionMet, result.outcome);
}

#[test]
fn session_id_reports_the_durable_sessions_id() {
    let session = session(Lifecycle::Running);

    assert_eq!(session.durable.facts().session_id, session.session_id());
}

#[test]
fn child_released_reports_whether_a_launch_already_released_to_the_shell() {
    let mut session = session(Lifecycle::Running);
    assert!(!session.child_released());

    session.child_released = true;

    assert!(session.child_released());
}

#[test]
fn into_durable_consumes_the_session_and_returns_its_owned_durable_record() {
    let session = session(Lifecycle::Running);
    let session_id = session.session_id();

    let durable = session.into_durable();

    assert_eq!(session_id, durable.facts().session_id);
}

fn a_control_seams<'a>(
    clock: &'a dyn Clock,
    timer: &'a dyn Timer,
    processes: &'a dyn BackgroundProcesses,
    tmux: &'a TmuxBackendSeams<'a>,
) -> ControlSeams<'a> {
    ControlSeams {
        timer,
        clock,
        processes,
        profile: &AlwaysAdmits,
        tmux,
    }
}

#[test]
fn handle_control_ignores_a_prepared_frame() {
    let mut session = session(Lifecycle::Starting);
    let clock = NeverWaits;
    let timer = NeverWaits;
    let processes = FakeProcesses { capture: None };
    let fixture = TmuxBackendFixture::new();
    let tmux_seams = fixture.seams();
    let seams = a_control_seams(&clock, &timer, &processes, &tmux_seams);
    let frame = ControlFrame {
        kind: ControlKind::Prepared,
        value: 0,
    };

    block_on(session.handle_control(frame, &seams, UnixMillis::new(0)));

    assert_eq!(Lifecycle::Starting, session.lifecycle);
}

#[test]
fn handle_control_does_nothing_once_closed_for_anything_but_an_exit_or_signal_frame() {
    let mut session = session(Lifecycle::Closed);
    session.close_committed = true;
    let clock = NeverWaits;
    let timer = NeverWaits;
    let processes = FakeProcesses { capture: None };
    let fixture = TmuxBackendFixture::new();
    let tmux_seams = fixture.seams();
    let seams = a_control_seams(&clock, &timer, &processes, &tmux_seams);
    let frame = ControlFrame {
        kind: ControlKind::ShellReady,
        value: 0,
    };

    block_on(session.handle_control(frame, &seams, UnixMillis::new(0)));

    assert_eq!(Lifecycle::Closed, session.lifecycle);
    assert!(session.term.is_none());
}

#[test]
fn handle_control_still_applies_a_command_exited_frame_once_closed() {
    let mut session = session(Lifecycle::Closed);
    session.close_committed = true;
    let clock = NeverWaits;
    let timer = NeverWaits;
    let processes = FakeProcesses { capture: None };
    let fixture = TmuxBackendFixture::new();
    let tmux_seams = fixture.seams();
    let seams = a_control_seams(&clock, &timer, &processes, &tmux_seams);
    let frame = ControlFrame {
        kind: ControlKind::CommandExited,
        value: 9,
    };

    block_on(session.handle_control(frame, &seams, UnixMillis::new(0)));

    assert_eq!(Some(ExitStatus::Code(9)), session.term);
    assert_eq!(Lifecycle::Closed, session.lifecycle);
}

#[test]
fn handle_control_shell_ready_publishes_the_child_once_a_tmux_backend_already_bridges_startup() {
    let mut session = session(Lifecycle::Starting);
    session.tmux_backend = Some(a_tmux_backend());
    let clock = NeverWaits;
    let timer = NeverWaits;
    let processes = FakeProcesses {
        capture: Some(Ok(token(RUN_A))),
    };
    let fixture = TmuxBackendFixture::new();
    let tmux_seams = fixture.seams();
    let seams = a_control_seams(&clock, &timer, &processes, &tmux_seams);
    let frame = ControlFrame {
        kind: ControlKind::ShellReady,
        value: 7,
    };

    block_on(session.handle_control(frame, &seams, UnixMillis::new(0)));

    assert_eq!(Lifecycle::Running, session.lifecycle);
    assert_eq!(Some(ProcessId::new(7).expect("a positive pid")), session.child_pid);
}

#[test]
fn handle_control_shell_ready_fails_closed_once_the_startup_boundary_cannot_be_established() {
    let mut session = session(Lifecycle::Starting);
    session.output_active = false;
    let clock = NeverWaits;
    let timer = NeverWaits;
    let processes = FakeProcesses { capture: None };
    let fixture = TmuxBackendFixture::new();
    let tmux_seams = fixture.seams();
    let seams = a_control_seams(&clock, &timer, &processes, &tmux_seams);
    let frame = ControlFrame {
        kind: ControlKind::ShellReady,
        value: 7,
    };

    block_on(session.handle_control(frame, &seams, UnixMillis::new(0)));

    assert_eq!(Lifecycle::Lost, session.lifecycle);
    assert_eq!(StructuredErrorCode::SessionLost, session.start_failure_code());
}

#[test]
fn handle_control_shell_ready_marks_the_session_lost_once_shell_ready_repeats_after_a_command_started() {
    let mut session = session(Lifecycle::Starting);
    session.command = Some(String::from("bash"));
    session.shell_ready_seen = true;
    let clock = NeverWaits;
    let timer = NeverWaits;
    let processes = FakeProcesses { capture: None };
    let fixture = TmuxBackendFixture::new();
    let tmux_seams = fixture.seams();
    let seams = a_control_seams(&clock, &timer, &processes, &tmux_seams);
    let frame = ControlFrame {
        kind: ControlKind::ShellReady,
        value: 0,
    };

    block_on(session.handle_control(frame, &seams, UnixMillis::new(0)));

    assert_eq!(Lifecycle::Lost, session.lifecycle);
    assert_eq!(StructuredErrorCode::SessionLost, session.start_failure_code());
}

#[test]
fn handle_control_shell_ready_records_the_first_sighting_once_a_command_is_pending() {
    let mut session = session(Lifecycle::Starting);
    session.command = Some(String::from("bash"));
    let clock = NeverWaits;
    let timer = NeverWaits;
    let processes = FakeProcesses { capture: None };
    let fixture = TmuxBackendFixture::new();
    let tmux_seams = fixture.seams();
    let seams = a_control_seams(&clock, &timer, &processes, &tmux_seams);
    let frame = ControlFrame {
        kind: ControlKind::ShellReady,
        value: 0,
    };

    block_on(session.handle_control(frame, &seams, UnixMillis::new(0)));

    assert!(session.shell_ready_seen);
    assert_eq!(Lifecycle::Starting, session.lifecycle);
}

#[test]
fn handle_control_command_started_fails_closed_without_a_command_pending() {
    let mut session = session(Lifecycle::Starting);
    let clock = NeverWaits;
    let timer = NeverWaits;
    let processes = FakeProcesses { capture: None };
    let fixture = TmuxBackendFixture::new();
    let tmux_seams = fixture.seams();
    let seams = a_control_seams(&clock, &timer, &processes, &tmux_seams);
    let frame = ControlFrame {
        kind: ControlKind::CommandStarted,
        value: 0,
    };

    block_on(session.handle_control(frame, &seams, UnixMillis::new(0)));

    assert_eq!(Lifecycle::Lost, session.lifecycle);
    assert_eq!(StructuredErrorCode::SessionLost, session.start_failure_code());
}

#[test]
fn handle_control_command_exited_delegates_to_set_term() {
    let mut session = session(Lifecycle::Running);
    let clock = NeverWaits;
    let timer = NeverWaits;
    let processes = FakeProcesses { capture: None };
    let fixture = TmuxBackendFixture::new();
    let tmux_seams = fixture.seams();
    let seams = a_control_seams(&clock, &timer, &processes, &tmux_seams);
    let frame = ControlFrame {
        kind: ControlKind::CommandExited,
        value: 3,
    };

    block_on(session.handle_control(frame, &seams, UnixMillis::new(0)));

    assert_eq!(Some(ExitStatus::Code(3)), session.term);
    assert_eq!(Lifecycle::Exited, session.lifecycle);
}

#[test]
fn handle_control_command_signal_delegates_to_set_term_for_a_valid_signal() {
    let mut session = session(Lifecycle::Running);
    let clock = NeverWaits;
    let timer = NeverWaits;
    let processes = FakeProcesses { capture: None };
    let fixture = TmuxBackendFixture::new();
    let tmux_seams = fixture.seams();
    let seams = a_control_seams(&clock, &timer, &processes, &tmux_seams);
    let frame = ControlFrame {
        kind: ControlKind::CommandSignal,
        value: 9,
    };

    block_on(session.handle_control(frame, &seams, UnixMillis::new(0)));

    assert_eq!(Some(ExitStatus::Signal(9)), session.term);
    assert_eq!(Lifecycle::Exited, session.lifecycle);
}

#[test]
fn handle_control_command_signal_marks_lost_for_an_out_of_range_signal() {
    let mut session = session(Lifecycle::Running);
    let clock = NeverWaits;
    let timer = NeverWaits;
    let processes = FakeProcesses { capture: None };
    let fixture = TmuxBackendFixture::new();
    let tmux_seams = fixture.seams();
    let seams = a_control_seams(&clock, &timer, &processes, &tmux_seams);
    let frame = ControlFrame {
        kind: ControlKind::CommandSignal,
        value: 0,
    };

    block_on(session.handle_control(frame, &seams, UnixMillis::new(0)));

    assert!(session.term.is_none());
    assert_eq!(Lifecycle::Lost, session.lifecycle);
}

#[test]
fn handle_control_startup_failed_maps_shell_unavailable_to_its_own_error_code() {
    let mut session = session(Lifecycle::Starting);
    let clock = NeverWaits;
    let timer = NeverWaits;
    let processes = FakeProcesses { capture: None };
    let fixture = TmuxBackendFixture::new();
    let tmux_seams = fixture.seams();
    let seams = a_control_seams(&clock, &timer, &processes, &tmux_seams);
    let frame = ControlFrame {
        kind: ControlKind::StartupFailed,
        value: 1,
    };

    block_on(session.handle_control(frame, &seams, UnixMillis::new(0)));

    assert_eq!(StructuredErrorCode::ShellUnavailable, session.start_failure_code());
}

#[test]
fn handle_control_startup_failed_maps_profile_and_control_failures_to_startup_failed() {
    for value in [2u32, 3u32] {
        let mut session = session(Lifecycle::Starting);
        let clock = NeverWaits;
        let timer = NeverWaits;
        let processes = FakeProcesses { capture: None };
        let fixture = TmuxBackendFixture::new();
        let tmux_seams = fixture.seams();
        let seams = a_control_seams(&clock, &timer, &processes, &tmux_seams);
        let frame = ControlFrame {
            kind: ControlKind::StartupFailed,
            value,
        };

        block_on(session.handle_control(frame, &seams, UnixMillis::new(0)));

        assert_eq!(
            StructuredErrorCode::StartupFailed,
            session.start_failure_code(),
            "value {value} should map to StartupFailed"
        );
    }
}

#[test]
fn handle_control_startup_failed_marks_lost_for_an_unrecognized_value() {
    let mut session = session(Lifecycle::Starting);
    let clock = NeverWaits;
    let timer = NeverWaits;
    let processes = FakeProcesses { capture: None };
    let fixture = TmuxBackendFixture::new();
    let tmux_seams = fixture.seams();
    let seams = a_control_seams(&clock, &timer, &processes, &tmux_seams);
    let frame = ControlFrame {
        kind: ControlKind::StartupFailed,
        value: 99,
    };

    block_on(session.handle_control(frame, &seams, UnixMillis::new(0)));

    assert_eq!(Lifecycle::Lost, session.lifecycle);
    assert_eq!(StructuredErrorCode::SessionLost, session.start_failure_code());
}

#[test]
fn handle_control_invalid_term_marks_the_session_lost() {
    let mut session = session(Lifecycle::Running);
    let clock = NeverWaits;
    let timer = NeverWaits;
    let processes = FakeProcesses { capture: None };
    let fixture = TmuxBackendFixture::new();
    let tmux_seams = fixture.seams();
    let seams = a_control_seams(&clock, &timer, &processes, &tmux_seams);
    let frame = ControlFrame {
        kind: ControlKind::InvalidTerm,
        value: 0,
    };

    block_on(session.handle_control(frame, &seams, UnixMillis::new(0)));

    assert_eq!(Lifecycle::Lost, session.lifecycle);
}

fn a_prepared_frame() -> LifecycleFrame {
    LifecycleFrame {
        kind: LifecycleKind::Prepared,
        value: 0,
    }
}

fn a_lifecycle_frame(kind: LifecycleKind, value: u32) -> LifecycleFrame {
    LifecycleFrame { kind, value }
}

#[test]
fn apply_recovered_tmux_frames_rejects_an_empty_history() {
    let mut session = session(Lifecycle::Starting);
    let clock = NeverWaits;
    let timer = NeverWaits;
    let processes = FakeProcesses { capture: None };
    let fixture = TmuxBackendFixture::new();
    let tmux_seams = fixture.seams();
    let seams = a_control_seams(&clock, &timer, &processes, &tmux_seams);

    let result = block_on(session.apply_recovered_tmux_frames(&[], &seams, UnixMillis::new(0)));

    assert_eq!(Err(InvalidTmuxLifecycleError), result);
}

#[test]
fn apply_recovered_tmux_frames_rejects_a_history_that_does_not_open_with_prepared() {
    let mut session = session(Lifecycle::Starting);
    let clock = NeverWaits;
    let timer = NeverWaits;
    let processes = FakeProcesses { capture: None };
    let fixture = TmuxBackendFixture::new();
    let tmux_seams = fixture.seams();
    let seams = a_control_seams(&clock, &timer, &processes, &tmux_seams);
    let frames = [a_lifecycle_frame(LifecycleKind::ShellReady, 0)];

    let result = block_on(session.apply_recovered_tmux_frames(&frames, &seams, UnixMillis::new(0)));

    assert_eq!(Err(InvalidTmuxLifecycleError), result);
}

#[test]
fn apply_recovered_tmux_frames_publishes_a_shell_ready_frame_when_no_command_is_queued() {
    let mut session = session(Lifecycle::Starting);
    let clock = NeverWaits;
    let timer = NeverWaits;
    let processes = FakeProcesses {
        capture: Some(Ok(token(RUN_A))),
    };
    let fixture = TmuxBackendFixture::new();
    let tmux_seams = fixture.seams();
    let seams = a_control_seams(&clock, &timer, &processes, &tmux_seams);
    let frames = [a_prepared_frame(), a_lifecycle_frame(LifecycleKind::ShellReady, 7)];

    let result = block_on(session.apply_recovered_tmux_frames(&frames, &seams, UnixMillis::new(0)));

    assert_eq!(Ok(()), result);
    assert_eq!(Some(ProcessId::new(7).expect("a positive pid")), session.child_pid);
}

#[test]
fn apply_recovered_tmux_frames_records_a_repeated_shell_ready_once_a_command_is_queued() {
    let mut session = session(Lifecycle::Starting);
    session.command = Some(String::from("cargo test"));
    let clock = NeverWaits;
    let timer = NeverWaits;
    let processes = FakeProcesses { capture: None };
    let fixture = TmuxBackendFixture::new();
    let tmux_seams = fixture.seams();
    let seams = a_control_seams(&clock, &timer, &processes, &tmux_seams);
    let frames = [a_prepared_frame(), a_lifecycle_frame(LifecycleKind::ShellReady, 0)];

    let result = block_on(session.apply_recovered_tmux_frames(&frames, &seams, UnixMillis::new(0)));

    assert_eq!(Ok(()), result);
    assert!(session.shell_ready_seen);
    assert!(session.child_pid.is_none());
}

#[test]
fn apply_recovered_tmux_frames_rejects_a_command_started_frame_before_shell_ready() {
    let mut session = session(Lifecycle::Starting);
    session.command = Some(String::from("cargo test"));
    let clock = NeverWaits;
    let timer = NeverWaits;
    let processes = FakeProcesses { capture: None };
    let fixture = TmuxBackendFixture::new();
    let tmux_seams = fixture.seams();
    let seams = a_control_seams(&clock, &timer, &processes, &tmux_seams);
    let frames = [a_prepared_frame(), a_lifecycle_frame(LifecycleKind::CommandStarted, 7)];

    let result = block_on(session.apply_recovered_tmux_frames(&frames, &seams, UnixMillis::new(0)));

    assert_eq!(Err(InvalidTmuxLifecycleError), result);
}

#[test]
fn apply_recovered_tmux_frames_publishes_a_command_started_frame_and_marks_the_output_cursor() {
    let mut session = session(Lifecycle::Starting);
    session.command = Some(String::from("cargo test"));
    session.shell_ready_seen = true;
    let clock = NeverWaits;
    let timer = NeverWaits;
    let processes = FakeProcesses {
        capture: Some(Ok(token(RUN_A))),
    };
    let fixture = TmuxBackendFixture::new();
    let tmux_seams = fixture.seams();
    let seams = a_control_seams(&clock, &timer, &processes, &tmux_seams);
    let frames = [a_prepared_frame(), a_lifecycle_frame(LifecycleKind::CommandStarted, 7)];

    let result = block_on(session.apply_recovered_tmux_frames(&frames, &seams, UnixMillis::new(0)));

    assert_eq!(Ok(()), result);
    assert_eq!(Some(ProcessId::new(7).expect("a positive pid")), session.child_pid);
    assert!(session.command_start_cursor.is_some());
}

#[test]
fn apply_recovered_tmux_frames_sets_term_on_a_command_exited_frame() {
    let mut session = session(Lifecycle::Running);
    session.screen_available = false;
    let clock = NeverWaits;
    let timer = NeverWaits;
    let processes = FakeProcesses { capture: None };
    let fixture = TmuxBackendFixture::new();
    let tmux_seams = fixture.seams();
    let seams = a_control_seams(&clock, &timer, &processes, &tmux_seams);
    let frames = [a_prepared_frame(), a_lifecycle_frame(LifecycleKind::CommandExited, 3)];

    let result = block_on(session.apply_recovered_tmux_frames(&frames, &seams, UnixMillis::new(0)));

    assert_eq!(Ok(()), result);
    assert_eq!(Some(ExitStatus::Code(3)), session.term);
}

#[test]
fn apply_recovered_tmux_frames_rejects_an_out_of_range_signal() {
    let mut session = session(Lifecycle::Running);
    session.screen_available = false;
    let clock = NeverWaits;
    let timer = NeverWaits;
    let processes = FakeProcesses { capture: None };
    let fixture = TmuxBackendFixture::new();
    let tmux_seams = fixture.seams();
    let seams = a_control_seams(&clock, &timer, &processes, &tmux_seams);
    let frames = [a_prepared_frame(), a_lifecycle_frame(LifecycleKind::CommandSignal, 0)];

    let result = block_on(session.apply_recovered_tmux_frames(&frames, &seams, UnixMillis::new(0)));

    assert_eq!(Err(InvalidTmuxLifecycleError), result);
}

#[test]
fn apply_recovered_tmux_frames_delegates_a_startup_failed_frame_to_handle_control() {
    let mut session = session(Lifecycle::Starting);
    let clock = NeverWaits;
    let timer = NeverWaits;
    let processes = FakeProcesses { capture: None };
    let fixture = TmuxBackendFixture::new();
    let tmux_seams = fixture.seams();
    let seams = a_control_seams(&clock, &timer, &processes, &tmux_seams);
    let frames = [a_prepared_frame(), a_lifecycle_frame(LifecycleKind::StartupFailed, 1)];

    let result = block_on(session.apply_recovered_tmux_frames(&frames, &seams, UnixMillis::new(0)));

    assert_eq!(Ok(()), result);
    assert_eq!(Lifecycle::Lost, session.lifecycle);
    assert_eq!(StructuredErrorCode::ShellUnavailable, session.start_failure_code());
}

#[test]
fn apply_recovered_tmux_frames_marks_lost_on_an_invalid_term_frame() {
    let mut session = session(Lifecycle::Starting);
    let clock = NeverWaits;
    let timer = NeverWaits;
    let processes = FakeProcesses { capture: None };
    let fixture = TmuxBackendFixture::new();
    let tmux_seams = fixture.seams();
    let seams = a_control_seams(&clock, &timer, &processes, &tmux_seams);
    let frames = [a_prepared_frame(), a_lifecycle_frame(LifecycleKind::InvalidTerm, 0)];

    let result = block_on(session.apply_recovered_tmux_frames(&frames, &seams, UnixMillis::new(0)));

    assert_eq!(Ok(()), result);
    assert_eq!(Lifecycle::Lost, session.lifecycle);
}

#[test]
fn apply_recovered_tmux_frames_skips_non_terminal_frames_once_already_running() {
    let mut session = session(Lifecycle::Running);
    session.screen_available = false;
    let original_command = session.command.clone();
    let clock = NeverWaits;
    let timer = NeverWaits;
    let processes = FakeProcesses { capture: None };
    let fixture = TmuxBackendFixture::new();
    let tmux_seams = fixture.seams();
    let seams = a_control_seams(&clock, &timer, &processes, &tmux_seams);
    let frames = [a_prepared_frame(), a_lifecycle_frame(LifecycleKind::ShellReady, 9)];

    let result = block_on(session.apply_recovered_tmux_frames(&frames, &seams, UnixMillis::new(0)));

    assert_eq!(Ok(()), result);
    assert_eq!(Lifecycle::Running, session.lifecycle);
    assert_eq!(original_command, session.command);
}

#[test]
fn stop_tmux_recovery_handles_clears_the_capture_and_the_output_flag_without_a_backend() {
    let mut session = session(Lifecycle::Starting);
    session.output_active = true;
    let fixture = TmuxBackendFixture::new();
    let tmux_seams = fixture.seams();

    block_on(session.stop_tmux_recovery_handles(&tmux_seams));

    assert!(!session.output_active);
    assert!(session.tmux_capture.is_none());
}

#[test]
fn stop_tmux_recovery_handles_stops_capture_on_a_present_backend() {
    let mut session = session(Lifecycle::Starting);
    session.tmux_backend = Some(a_tmux_backend());
    session.output_active = true;
    let fixture = TmuxBackendFixture::new();
    let tmux_seams = fixture.seams();

    block_on(session.stop_tmux_recovery_handles(&tmux_seams));

    assert!(!session.output_active);
}

#[test]
fn cleanup_definitive_tmux_recovery_attempt_is_a_no_op_without_a_tmux_backend() {
    let mut session = session(Lifecycle::Starting);
    let fixture = TmuxBackendFixture::new();
    let tmux_seams = fixture.seams();

    let result = block_on(session.cleanup_definitive_tmux_recovery_attempt(&tmux_seams));

    assert!(result.is_ok());
    assert!(session.tmux_backend.is_none());
}

#[test]
fn cleanup_definitive_tmux_recovery_attempt_always_clears_the_backend_slot() {
    let mut session = session(Lifecycle::Starting);
    session.tmux_backend = Some(a_tmux_backend());
    let fixture = TmuxBackendFixture::new();
    let tmux_seams = fixture.seams();

    let _ = block_on(session.cleanup_definitive_tmux_recovery_attempt(&tmux_seams));

    assert!(session.tmux_backend.is_none());
}

#[test]
#[should_panic(expected = "a definitive tmux recovery cleanup only ever runs before a backend is handed to drive")]
fn cleanup_definitive_tmux_recovery_attempt_asserts_the_backend_has_not_started() {
    let mut session = session(Lifecycle::Starting);
    session.backend_started = true;
    let fixture = TmuxBackendFixture::new();
    let tmux_seams = fixture.seams();

    let _ = block_on(session.cleanup_definitive_tmux_recovery_attempt(&tmux_seams));
}

#[test]
fn finalize_backend_is_a_no_op_when_the_backend_never_started() {
    let mut session = session(Lifecycle::Starting);

    session.finalize_backend();

    assert!(!session.backend_started);
}

#[test]
fn finalize_backend_clears_backend_started_once_set() {
    let mut session = session(Lifecycle::Starting);
    session.backend_started = true;

    session.finalize_backend();

    assert!(!session.backend_started);
}

#[test]
#[should_panic(expected = "a recovery attempt is only torn down before a backend is handed to drive")]
fn deinit_recovery_attempt_asserts_the_backend_has_not_started() {
    let mut session = session(Lifecycle::Starting);
    session.backend_started = true;
    let fixture = TmuxBackendFixture::new();
    let tmux_seams = fixture.seams();

    block_on(session.deinit_recovery_attempt(&tmux_seams));
}

#[test]
fn deinit_recovery_attempt_clears_the_backend_slot_and_marks_not_live() {
    let tracker = RecordingTracker::default();
    let mut session = session_with_tracker(Lifecycle::Starting, tracker.clone());
    session.tmux_backend = Some(a_tmux_backend());
    session.mark_live();
    let fixture = TmuxBackendFixture::new();
    let tmux_seams = fixture.seams();

    block_on(session.deinit_recovery_attempt(&tmux_seams));

    assert!(session.tmux_backend.is_none());
    assert_eq!(vec![true, false], *tracker.live_calls.borrow());
}

#[test]
fn deinit_recovered_registry_attempt_delegates_to_deinit_recovery_attempt_when_the_backend_never_started() {
    let mut session = session(Lifecycle::Starting);
    session.tmux_backend = Some(a_tmux_backend());
    let fixture = TmuxBackendFixture::new();
    let tmux_seams = fixture.seams();

    block_on(session.deinit_recovered_registry_attempt(&tmux_seams));

    assert!(session.tmux_backend.is_none());
    assert!(!session.backend_detaching);
}

#[test]
fn deinit_recovered_registry_attempt_stops_capture_and_clears_backend_started_once_the_backend_had_started() {
    let mut session = session(Lifecycle::Starting);
    session.backend_started = true;
    session.tmux_backend = Some(a_tmux_backend());
    session.tmux_capture = Some(Box::new(ScriptedConnection::new(vec![])));
    let fixture = TmuxBackendFixture::new();
    let tmux_seams = fixture.seams();

    block_on(session.deinit_recovered_registry_attempt(&tmux_seams));

    assert!(session.backend_detaching);
    assert!(session.tmux_capture.is_none());
    assert!(!session.backend_started);
    assert!(session.tmux_backend.is_none());
}

#[test]
fn final_owner_shutdown_detaches_tmux_without_losing_its_recoverable_lifecycle() {
    let mut session = session(Lifecycle::Running);
    session.tmux_backend = Some(a_tmux_backend());
    session.backend_started = true;
    let fixture = TmuxBackendFixture::new();
    block_on(session.finish_owner_shutdown(UnixMillis::new(0), &fixture.seams()));
    assert_eq!(session.lifecycle, Lifecycle::Running);
    assert!(session.backend_detaching);
    assert!(session.tmux_backend.is_none());
    assert!(!session.backend_started);
}

#[test]
fn final_owner_shutdown_keeps_native_loss_in_the_durable_record() {
    let mut session = session(Lifecycle::Running);
    session.native_handle = Some(ResidentTerminalHandle::new(Box::new(ScriptedTerminalHandle::new())));
    session.backend_started = true;
    let fixture = TmuxBackendFixture::new();
    block_on(session.finish_owner_shutdown(UnixMillis::new(0), &fixture.seams()));
    assert_eq!(session.lifecycle, Lifecycle::Lost);
    assert_eq!(session.durable.record().lifecycle, Lifecycle::Lost);
    assert!(session.input_quiesced);
    assert!(!session.backend_started);
}

#[test]
fn deinit_clears_tmux_capture_when_the_backend_never_started() {
    let mut session = session(Lifecycle::Closed);
    session.tmux_capture = Some(Box::new(ScriptedConnection::new(vec![])));
    let processes = FakeProcesses::default();
    let lineage = FakeLineage::new(Ok(()));
    let fixture = TmuxBackendFixture::new();
    let tmux_seams = fixture.seams();

    block_on(session.deinit(&lineage, &processes, &tmux_seams));

    assert!(session.tmux_capture.is_none());
}

#[test]
fn deinit_closes_the_terminal_a_finished_session_still_holds() {
    let mut session = session(Lifecycle::Closed);
    let terminal = ScriptedTerminalHandle::new();
    session.native_handle = Some(ResidentTerminalHandle::new(Box::new(terminal.clone())));
    session.backend_started = true;
    session.finalize_backend();
    let processes = FakeProcesses::default();
    let lineage = FakeLineage::new(Ok(()));
    let fixture = TmuxBackendFixture::new();
    let tmux_seams = fixture.seams();

    block_on(session.deinit(&lineage, &processes, &tmux_seams));

    assert!(session.native_handle.is_none());
    assert_eq!(terminal.closed(), Some(Duration::ZERO));
}

#[test]
fn deinit_finalizes_a_started_backend_instead_of_treating_it_as_unlaunched() {
    let mut session = session(Lifecycle::Closed);
    session.backend_started = true;
    let processes = FakeProcesses::default();
    let lineage = FakeLineage::new(Ok(()));
    let fixture = TmuxBackendFixture::new();
    let tmux_seams = fixture.seams();

    block_on(session.deinit(&lineage, &processes, &tmux_seams));

    assert!(!session.backend_started);
}

#[test]
fn deinit_clears_the_tmux_backend_slot_and_marks_the_session_not_live() {
    let tracker = RecordingTracker::default();
    let mut session = session_with_tracker(Lifecycle::Closed, tracker.clone());
    session.tmux_backend = Some(a_tmux_backend());
    session.close_committed = true;
    session.mark_live();
    let processes = FakeProcesses::default();
    let lineage = FakeLineage::new(Ok(()));
    let fixture = TmuxBackendFixture::new();
    let tmux_seams = fixture.seams();

    block_on(session.deinit(&lineage, &processes, &tmux_seams));

    assert!(session.tmux_backend.is_none());
    assert_eq!(vec![true, false], *tracker.live_calls.borrow());
}

#[test]
fn publish_started_fails_closed_for_a_pid_too_large_to_represent() {
    let mut session = session(Lifecycle::Starting);
    let processes = FakeProcesses { capture: None };

    block_on(session.publish_started(u32::MAX, &processes, UnixMillis::new(0)));

    assert_eq!(Lifecycle::Lost, session.lifecycle);
    assert_eq!(StructuredErrorCode::SessionLost, session.start_failure_code());
}

#[test]
fn publish_started_fails_closed_once_identity_capture_fails() {
    let mut session = session(Lifecycle::Starting);
    let processes = FakeProcesses {
        capture: Some(Err(BackgroundProcessError::IdentityIndeterminate)),
    };

    block_on(session.publish_started(7, &processes, UnixMillis::new(0)));

    assert_eq!(Lifecycle::Lost, session.lifecycle);
    assert_eq!(
        StructuredErrorCode::ProcessIdentityUnavailable,
        session.start_failure_code()
    );
}

#[test]
fn publish_started_rejects_once_the_lifecycle_is_not_starting() {
    let mut session = session(Lifecycle::Running);
    let processes = FakeProcesses {
        capture: Some(Ok(token(RUN_A))),
    };

    block_on(session.publish_started(7, &processes, UnixMillis::new(0)));

    assert_eq!(Lifecycle::Lost, session.lifecycle);
}

#[test]
fn publish_started_rejects_once_a_different_child_already_holds_the_slot() {
    let mut session = session(Lifecycle::Starting);
    session.child_pid = Some(ProcessId::new(3).expect("a positive pid"));
    let processes = FakeProcesses {
        capture: Some(Ok(token(RUN_A))),
    };

    block_on(session.publish_started(7, &processes, UnixMillis::new(0)));

    assert_eq!(Lifecycle::Lost, session.lifecycle);
    assert_eq!(Some(ProcessId::new(3).expect("a positive pid")), session.child_pid);
}

#[test]
fn publish_started_records_the_child_once_admitted() {
    let mut session = session(Lifecycle::Starting);
    let processes = FakeProcesses {
        capture: Some(Ok(token(RUN_A))),
    };

    block_on(session.publish_started(7, &processes, UnixMillis::new(0)));

    assert_eq!(Lifecycle::Running, session.lifecycle);
    assert_eq!(Some(ProcessId::new(7).expect("a positive pid")), session.child_pid);
    assert_eq!(Some(token(RUN_A)), session.child_token);
    assert!(!session.recovered_start_identity);
}

#[test]
fn publish_started_reuses_the_recovered_token_instead_of_capturing_a_new_one() {
    let mut session = session(Lifecycle::Starting);
    session.recovered_start_identity = true;
    session.child_pid = Some(ProcessId::new(7).expect("a positive pid"));
    session.child_token = Some(token(RUN_B));
    let processes = FakeProcesses { capture: None };

    block_on(session.publish_started(7, &processes, UnixMillis::new(0)));

    assert_eq!(Lifecycle::Running, session.lifecycle);
    assert_eq!(Some(token(RUN_B)), session.child_token);
    assert!(!session.recovered_start_identity);
}

#[test]
fn set_term_finishes_the_session_once_a_close_is_already_committed() {
    let mut session = session(Lifecycle::Running);
    session.close_committed = true;

    block_on(session.set_term(ExitStatus::Code(0), UnixMillis::new(0), &AlwaysAdmits));

    assert_eq!(Some(ExitStatus::Code(0)), session.term);
    assert_eq!(Lifecycle::Closed, session.lifecycle);
}

#[test]
fn set_term_persists_a_startup_failure_once_a_starting_sessions_child_never_ran() {
    let mut session = session(Lifecycle::Starting);

    block_on(session.set_term(ExitStatus::Code(1), UnixMillis::new(0), &AlwaysAdmits));

    assert!(session.term.is_none());
    assert_eq!(Lifecycle::Lost, session.lifecycle);
    assert_eq!(StructuredErrorCode::StartupFailed, session.start_failure_code());
}

#[test]
fn set_term_does_nothing_once_the_session_is_not_running_or_starting() {
    let mut session = session(Lifecycle::Lost);

    block_on(session.set_term(ExitStatus::Code(1), UnixMillis::new(0), &AlwaysAdmits));

    assert!(session.term.is_none());
    assert_eq!(Lifecycle::Lost, session.lifecycle);
}

#[test]
fn set_term_persists_a_clean_exit_and_moves_the_session_to_exited() {
    let mut session = session(Lifecycle::Running);

    block_on(session.set_term(ExitStatus::Code(0), UnixMillis::new(0), &AlwaysAdmits));

    assert_eq!(Some(ExitStatus::Code(0)), session.term);
    assert_eq!(Lifecycle::Exited, session.lifecycle);
}

#[test]
fn set_term_persists_a_signal_termination() {
    let mut session = session(Lifecycle::Running);

    block_on(session.set_term(ExitStatus::Signal(9), UnixMillis::new(0), &AlwaysAdmits));

    assert_eq!(Some(ExitStatus::Signal(9)), session.term);
    assert_eq!(Lifecycle::Exited, session.lifecycle);
}

#[test]
fn fail_closed_marks_a_starting_session_lost_with_the_given_code() {
    let mut session = session(Lifecycle::Starting);

    block_on(session.fail_closed(StructuredErrorCode::ShellUnavailable, UnixMillis::new(0)));

    assert_eq!(Lifecycle::Lost, session.lifecycle);
    assert_eq!(StructuredErrorCode::ShellUnavailable, session.start_failure_code());
}

#[test]
fn fail_closed_overwrites_an_already_recorded_failure_code() {
    let mut session = session(Lifecycle::Running);
    session.start_failure = Some(StructuredErrorCode::SessionLost);

    block_on(session.fail_closed(StructuredErrorCode::StartupFailed, UnixMillis::new(0)));

    assert_eq!(StructuredErrorCode::StartupFailed, session.start_failure_code());
}

#[test]
fn fail_closed_does_nothing_once_the_session_is_already_finished() {
    let mut session = session(Lifecycle::Exited);

    block_on(session.fail_closed(StructuredErrorCode::ShellUnavailable, UnixMillis::new(0)));

    assert_eq!(Lifecycle::Exited, session.lifecycle);
    assert!(session.start_failure.is_none());
}

#[test]
fn mark_lost_marks_a_running_session_lost_with_the_default_failure_code() {
    let mut session = session(Lifecycle::Running);

    block_on(session.mark_lost(UnixMillis::new(0)));

    assert_eq!(Lifecycle::Lost, session.lifecycle);
    assert_eq!(StructuredErrorCode::SessionLost, session.start_failure_code());
}

#[test]
fn mark_lost_keeps_an_already_recorded_failure_code() {
    let mut session = session(Lifecycle::Starting);
    session.start_failure = Some(StructuredErrorCode::ShellUnavailable);

    block_on(session.mark_lost(UnixMillis::new(0)));

    assert_eq!(StructuredErrorCode::ShellUnavailable, session.start_failure_code());
}

#[test]
fn mark_lost_does_nothing_once_the_session_is_already_finished() {
    let mut session = session(Lifecycle::Closed);

    block_on(session.mark_lost(UnixMillis::new(0)));

    assert_eq!(Lifecycle::Closed, session.lifecycle);
    assert!(session.start_failure.is_none());
}

#[test]
fn signal_from_raw_refuses_zero_and_values_past_the_signal_range() {
    assert_eq!(None, signal_from_raw(0));
    assert_eq!(None, signal_from_raw(256));
}

#[test]
fn signal_from_raw_accepts_the_full_in_range_signal_span() {
    assert_eq!(Some(1), signal_from_raw(1));
    assert_eq!(Some(255), signal_from_raw(255));
}

#[test]
fn translate_lifecycle_kind_maps_every_variant_onto_its_control_counterpart() {
    assert_eq!(ControlKind::Prepared, translate_lifecycle_kind(LifecycleKind::Prepared));
    assert_eq!(
        ControlKind::ShellReady,
        translate_lifecycle_kind(LifecycleKind::ShellReady)
    );
    assert_eq!(
        ControlKind::CommandStarted,
        translate_lifecycle_kind(LifecycleKind::CommandStarted)
    );
    assert_eq!(
        ControlKind::CommandExited,
        translate_lifecycle_kind(LifecycleKind::CommandExited)
    );
    assert_eq!(
        ControlKind::CommandSignal,
        translate_lifecycle_kind(LifecycleKind::CommandSignal)
    );
    assert_eq!(
        ControlKind::StartupFailed,
        translate_lifecycle_kind(LifecycleKind::StartupFailed)
    );
    assert_eq!(
        ControlKind::InvalidTerm,
        translate_lifecycle_kind(LifecycleKind::InvalidTerm)
    );
}

struct ScriptedConnection {
    responses: RefCell<std::collections::VecDeque<Received>>,
}

impl ScriptedConnection {
    fn new(responses: Vec<Received>) -> Self {
        Self {
            responses: RefCell::new(responses.into()),
        }
    }
}

#[async_trait]
impl PrivateConnection for ScriptedConnection {
    async fn receive_exact(
        &mut self,
        _len: usize,
        _within: Duration,
    ) -> Result<Vec<u8>, trogonai_harness_host::PrivateListenerError> {
        unimplemented!("drive_output never reads a fixed-size frame off the capture")
    }

    async fn receive(&mut self, _within: Duration) -> Result<Received, trogonai_harness_host::PrivateListenerError> {
        Ok(self.responses.borrow_mut().pop_front().unwrap_or(Received::Closed))
    }

    async fn respond(&mut self, _bytes: &[u8]) -> Result<(), trogonai_harness_host::PrivateListenerError> {
        unimplemented!("drive_output never writes back on the capture connection")
    }
}

struct DriveOutputFixture {
    clock: FixedTime,
}

impl DriveOutputFixture {
    fn new() -> Self {
        Self {
            clock: FixedTime(SystemTime::UNIX_EPOCH),
        }
    }
}

#[test]
fn drive_output_sends_done_at_once_without_a_capture_to_read() {
    let session = Rc::new(super::Mutex::new(session(Lifecycle::Running)));
    let fixture = DriveOutputFixture::new();
    let stop_output = Rc::new(Cell::new(false));
    let (done_tx, done_rx) = oneshot::channel();

    block_on(drive_output(
        &session,
        &fixture.clock,
        &AlwaysAdmits,
        &stop_output,
        done_tx,
    ));

    assert!(block_on(done_rx).is_ok());
}

#[test]
fn drive_output_relays_bytes_until_the_connection_closes_and_then_clears_output_active() {
    let mut initial = session(Lifecycle::Running);
    initial.output_active = true;
    initial.tmux_capture = Some(Box::new(ScriptedConnection::new(vec![
        Received::Bytes(b"hi".to_vec()),
        Received::Closed,
    ])));
    let session = Rc::new(super::Mutex::new(initial));
    let fixture = DriveOutputFixture::new();
    let stop_output = Rc::new(Cell::new(false));
    let (done_tx, done_rx) = oneshot::channel();

    block_on(drive_output(
        &session,
        &fixture.clock,
        &AlwaysAdmits,
        &stop_output,
        done_tx,
    ));

    assert!(block_on(done_rx).is_ok());
    let mut guard = block_on(session.lock());
    assert!(!guard.output_active);
    assert!(guard.tmux_capture.is_none());
    assert!(
        block_on(
            guard
                .durable
                .contains(b"hi", RawCursor::new(NonZeroU64::new(1).unwrap(), 0))
        )
        .expect("the relayed bytes are readable back out of durable output")
    );
}

struct FullDriveFixture {
    clock: trogonai_harness_host::memory::FixedClock,
    timer: trogonai_harness_host::memory::FixedTimer,
    processes: trogonai_harness_host::background_process::UnavailableProcesses,
    profile: AlwaysAdmits,
    environment: trogonai_harness_host::NoEnvironment,
    lineage: trogonai_harness_host::process_lineage::NoProcessLineage,
    tmux: TmuxBackendFixture,
}

impl FullDriveFixture {
    fn new() -> Self {
        let clock = trogonai_harness_host::memory::FixedClock::new();
        let timer = trogonai_harness_host::memory::FixedTimer::on(clock.clone());
        Self {
            clock,
            timer,
            processes: trogonai_harness_host::background_process::UnavailableProcesses,
            profile: AlwaysAdmits,
            environment: trogonai_harness_host::NoEnvironment,
            lineage: trogonai_harness_host::process_lineage::NoProcessLineage,
            tmux: TmuxBackendFixture::new(),
        }
    }
}

/// Exercises the full [`Session::drive`] so a native session without a tmux backend
/// cannot be mistaken for a tmux session whose backend disappeared mid-drive.
fn drive_full(session: &Rc<super::Mutex<Session>>, fixture: &mut FullDriveFixture) {
    let tmux = fixture.tmux.seams();

    block_on(Session::drive(
        Rc::clone(session),
        DriveSeams {
            timer: &fixture.timer,
            clock: &fixture.clock,
            processes: &fixture.processes,
            profile: &fixture.profile,
            tmux: &tmux,
            environment: &fixture.environment,
            lineage: &fixture.lineage,
        },
    ));
}

#[test]
fn a_native_session_with_no_tmux_backend_reaches_exited_through_drive_without_the_tmux_control_sub_future_marking_it_lost()
 {
    let handle = ScriptedTerminalHandle::new().saying(trogonai_harness_host::terminal_session::TerminalEvent::Ended(
        ExitStatus::Code(0),
    ));
    let mut initial = session(Lifecycle::Running);
    initial.native_handle = Some(ResidentTerminalHandle::new(Box::new(handle)));
    let session_cell = Rc::new(super::Mutex::new(initial));
    let mut fixture = FullDriveFixture::new();

    drive_full(&session_cell, &mut fixture);

    let guard = block_on(session_cell.lock());
    assert_eq!(Lifecycle::Exited, guard.lifecycle);
    assert_eq!(Some(ExitStatus::Code(0)), guard.term);
}

#[test]
fn a_native_session_with_no_tmux_backend_and_no_events_is_still_marked_lost_by_the_native_control_sub_future() {
    let handle = ScriptedTerminalHandle::new();
    let mut initial = session(Lifecycle::Running);
    initial.native_handle = Some(ResidentTerminalHandle::new(Box::new(handle)));
    let session_cell = Rc::new(super::Mutex::new(initial));
    let mut fixture = FullDriveFixture::new();

    drive_full(&session_cell, &mut fixture);

    let guard = block_on(session_cell.lock());
    assert_eq!(Lifecycle::Lost, guard.lifecycle);
    assert_eq!(Some(StructuredErrorCode::SessionLost), guard.start_failure);
}

fn start_persistence() -> StartPersistence {
    StartPersistence::new(a_grant(), HolderProof::new([7u8; 32]).expect("nonzero"))
}

fn start_request(target: StartTarget, shell: ShellSpec, dimensions: Option<Dimensions>) -> StartRequest {
    StartRequest::new(
        AbsolutePath::new("/workspace").expect("a well-formed path"),
        target,
        shell,
        Backend::Native,
        None,
        dimensions,
        None,
    )
    .expect("a start with no persistence to misplace is never misplaced")
}

#[test]
fn init_builds_a_starting_session_for_a_shell_target_with_the_users_login_shell() {
    let request = start_request(StartTarget::Shell { wait: None }, ShellSpec::UserLogin, None);

    let session = block_on(Session::init(
        Box::new(SilentTracker),
        writable_capability(),
        &crate::store::owner_fixture::instance_identity(0x7e, 4242),
        SessionId::new("r-session").expect("a well-formed session id"),
        &request,
        start_persistence(),
        Some(Path::new("/bin/bash")),
        TargetOs::Linux,
        Options::default(),
        &FixedEntropy(0xab),
        &AlwaysAdmits,
        UnixMillis::new(0),
    ))
    .expect("a well-formed shell request starts");

    assert_eq!(session.lifecycle, Lifecycle::Starting);
    assert!(!session.live_counted);
    assert!(session.command.is_none());
    assert!(session.startup_match.is_none());
    assert_eq!(
        session.dimensions,
        Dimensions::new(24, 80).expect("the default terminal size")
    );
}

/// Pins the `request.dimensions()` branch `Session.init` takes when a
/// request names its own size, rather than falling back to
/// `native_session::DEFAULT_DIMENSIONS`.
#[test]
fn init_uses_the_requests_own_dimensions_when_it_names_them() {
    let requested = Dimensions::new(10, 40).expect("a well-formed size");
    let request = start_request(
        StartTarget::Shell { wait: None },
        ShellSpec::Executable {
            path: ShellPath::new("/bin/bash").expect("a well-formed shell path"),
            clean_start: false,
        },
        Some(requested),
    );

    let session = block_on(Session::init(
        Box::new(SilentTracker),
        writable_capability(),
        &crate::store::owner_fixture::instance_identity(0x7e, 4242),
        SessionId::new("r-session").expect("a well-formed session id"),
        &request,
        start_persistence(),
        None,
        TargetOs::Linux,
        Options::default(),
        &FixedEntropy(0xab),
        &AlwaysAdmits,
        UnixMillis::new(0),
    ))
    .expect("an executable shell needs no configured login shell");

    assert_eq!(session.dimensions, requested);
}

#[test]
fn init_extracts_the_command_and_match_pattern_from_a_command_target() {
    let pattern = MatchPattern::new("done").expect("a well-formed pattern");
    let request = start_request(
        StartTarget::Command {
            command: CommandText::new("ls").expect("a well-formed command"),
            wait: StartWait::Until {
                condition: ReturnCondition::Match(pattern.clone()),
                ceiling_ms: NonZeroU64::new(500).expect("nonzero"),
            },
        },
        ShellSpec::Executable {
            path: ShellPath::new("/bin/bash").expect("a well-formed shell path"),
            clean_start: false,
        },
        None,
    );

    let session = block_on(Session::init(
        Box::new(SilentTracker),
        writable_capability(),
        &crate::store::owner_fixture::instance_identity(0x7e, 4242),
        SessionId::new("r-session").expect("a well-formed session id"),
        &request,
        start_persistence(),
        None,
        TargetOs::Linux,
        Options::default(),
        &FixedEntropy(0xab),
        &AlwaysAdmits,
        UnixMillis::new(0),
    ))
    .expect("an executable shell needs no configured login shell");

    assert_eq!(session.command.as_deref(), Some("ls"));
    assert_eq!(session.startup_match, Some(pattern));
}

#[test]
fn init_reports_the_shell_resolution_failure_when_no_login_shell_is_configured() {
    let request = start_request(StartTarget::Shell { wait: None }, ShellSpec::UserLogin, None);

    let result = block_on(Session::init(
        Box::new(SilentTracker),
        writable_capability(),
        &crate::store::owner_fixture::instance_identity(0x7e, 4242),
        SessionId::new("r-session").expect("a well-formed session id"),
        &request,
        start_persistence(),
        None,
        TargetOs::Linux,
        Options::default(),
        &FixedEntropy(0xab),
        &AlwaysAdmits,
        UnixMillis::new(0),
    ));

    assert!(matches!(
        result,
        Err(InitSessionError::Shell(InvocationError::MissingLoginShell))
    ));
}

#[test]
fn a_recover_tmux_error_is_a_definitive_loss_exactly_for_the_contract_nine_names() {
    let definitive: Vec<RecoverTmuxError> = vec![
        RecoverTmuxBackendError::Missing(TmuxRecoveryMissingError).into(),
        TmuxRecoveryReplacedError.into(),
        RecoverTmuxBackendError::Ownership(OwnedSessionPresentError::Replaced(TmuxRecoveryReplacedError)).into(),
        RecoverTmuxBackendError::Pane(ValidateOwnedPaneError::Replaced(TmuxRecoveryReplacedError)).into(),
        TmuxCompletionUnavailableError.into(),
        ReadLifecycleError::Malformed(MalformedTmuxLifecycleError).into(),
        ShellIdentityError::Load(LoadShellIdentityError::Malformed(MalformedTmuxShellIdentityError)).into(),
        RecoverTmuxBackendError::Manifest(LoadOwnedManifestError::Load(LoadManifestError::Malformed(
            MalformedTmuxManifestError,
        )))
        .into(),
        RecoverTmuxBackendError::Pane(ValidateOwnedPaneError::Malformed(MalformedTmuxPaneError)).into(),
        CaptureScreenError::Pane(InspectPaneError::Malformed(MalformedTmuxPaneError)).into(),
        ShellIdentityError::Missing(TmuxRecoveryShellIdentityMissingError).into(),
    ];
    for error in &definitive {
        assert!(
            error.is_definitive_recovery_loss(),
            "expected a definitive loss: {error}"
        );
    }

    let not_definitive: Vec<RecoverTmuxError> = vec![
        TmuxRecoveryIdentityUnavailableError.into(),
        TmuxChildIdentityUnavailableError.into(),
    ];
    for error in &not_definitive {
        assert!(
            !error.is_definitive_recovery_loss(),
            "expected no definitive loss: {error}"
        );
    }
}

#[test]
fn init_recovered_rebuilds_a_fresh_session_from_its_durable_record() {
    let durable = a_durable_session();

    let (session, scope) = block_on(Session::init_recovered(
        Box::new(SilentTracker),
        durable,
        UnixMillis::new(5),
    ))
    .expect("a freshly created session recovers");

    assert_eq!(Lifecycle::Starting, session.lifecycle);
    assert_eq!(Dimensions::new(24, 80).expect("a well-formed size"), session.dimensions);
    assert!(session.screen_available);
    assert!(!session.shell_ready_seen);
    assert_eq!(None, session.command);
    assert_eq!(None, session.child_pid);
    assert_eq!(None, session.child_token);
    assert_eq!(None, session.term);
    assert_eq!("/workspace", scope.workspace_root);
}

#[test]
fn init_recovered_recovers_pid_token_and_exit_status_from_the_record() {
    let mut durable = a_durable_session();
    let running_token = token(RUN_A);
    block_on(durable.mark_started("4242".to_string(), &running_token, UnixMillis::new(1)))
        .expect("a starting session can mark its child started");
    block_on(durable.persist_termination(PersistedTermination::Exited(0), UnixMillis::new(2)))
        .expect("a running session can persist its termination");

    let (session, _scope) = block_on(Session::init_recovered(
        Box::new(SilentTracker),
        durable,
        UnixMillis::new(3),
    ))
    .expect("a recovered session with a settled termination recovers");

    assert_eq!(Some(ProcessId::new(4242).expect("a positive pid")), session.child_pid);
    assert_eq!(Some(running_token), session.child_token);
    assert_eq!(Some(ExitStatus::Code(0)), session.term);
    assert_eq!(Lifecycle::Exited, session.lifecycle);
    assert!(!session.shell_ready_seen);
}

/// The `.signal` arm of `initRecovered`'s termination mapping folds
/// through [`signal_from_raw`] the same way [`Session::set_term`]'s own
/// mapping does; this pins it independently since `initRecovered` reads
/// the signal back out of a persisted record rather than off a live
/// [`ExitStatus`].
#[test]
fn init_recovered_maps_a_persisted_signal_termination_through_signal_from_raw() {
    let mut durable = a_durable_session();
    block_on(durable.mark_started("1".to_string(), &token(RUN_A), UnixMillis::new(1)))
        .expect("a starting session can mark its child started");
    block_on(durable.persist_termination(PersistedTermination::Signal(9), UnixMillis::new(2)))
        .expect("a running session can persist its termination");

    let (session, _scope) = block_on(Session::init_recovered(
        Box::new(SilentTracker),
        durable,
        UnixMillis::new(3),
    ))
    .expect("a recovered session with a signalled termination recovers");

    assert_eq!(Some(ExitStatus::Signal(9)), session.term);
}

#[test]
fn init_recovered_falls_back_to_a_fresh_grid_when_the_screen_cannot_be_reconstructed() {
    let mut durable = a_durable_session();
    block_on(durable.append(b"hello", UnixMillis::new(1), &AlwaysAdmits)).expect("appends");
    block_on(durable.begin_raw_gap(UnixMillis::new(2))).expect("a live session can open a raw gap");

    let (session, _scope) = block_on(Session::init_recovered(
        Box::new(SilentTracker),
        durable,
        UnixMillis::new(3),
    ))
    .expect("a raw gap degrades to a fresh grid rather than failing recovery");

    assert!(!session.screen_available);
    assert_eq!(Dimensions::new(24, 80).expect("a well-formed size"), session.dimensions);
}
