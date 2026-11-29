use std::sync::Mutex;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::{
    LineageError, ParentEnvironment, ProcessEntry, ProcessGroupId, ProcessIdentity, SignalError,
};

use super::*;

fn pid(raw: i32) -> ProcessId {
    ProcessId::new(raw).expect("a static process id")
}

fn entry(raw: i32, parent: Option<i32>) -> ProcessEntry {
    ProcessEntry {
        pid: pid(raw),
        parent: parent.map(pid),
        identity: ProcessIdentity::StartedAt(raw as u64),
        parent_identity: None,
    }
}

/// A machine whose process table changes as it is signalled.
#[derive(Default)]
struct Machine {
    table: Mutex<Vec<ProcessEntry>>,
    own: Option<i32>,
    sessions: std::collections::HashMap<i32, i32>,
    signalled: Mutex<Vec<(i32, Signal)>>,
    unreadable: bool,
}

impl Machine {
    fn running(table: Vec<ProcessEntry>, own: i32) -> Self {
        Self {
            table: Mutex::new(table),
            own: Some(own),
            ..Self::default()
        }
    }

    /// Puts each `(pid, session)` in that session. A process left out
    /// is in a session the machine cannot read.
    fn in_sessions(mut self, sessions: &[(i32, i32)]) -> Self {
        self.sessions.extend(sessions.iter().copied());
        self
    }

    fn alive(&self, raw: i32) -> bool {
        self.table
            .lock()
            .expect("a test lock is never poisoned")
            .iter()
            .any(|entry| entry.pid.get() == raw)
    }

    fn seen(&self) -> Vec<(i32, Signal)> {
        self.signalled.lock().expect("a test lock is never poisoned").clone()
    }
}

#[async_trait]
impl ProcessLineage for Machine {
    async fn table(&self) -> Result<Vec<ProcessEntry>, LineageError> {
        if self.unreadable {
            return Err(LineageError::Unsupported);
        }
        Ok(self.table.lock().expect("a test lock is never poisoned").clone())
    }

    async fn process_group(&self, pid: ProcessId) -> ProcessGroupState {
        ProcessGroupState::Found(ProcessGroupId::new(pid.get()).expect("a static group id"))
    }

    async fn session(&self, pid: ProcessId) -> SessionState {
        if self.own != Some(pid.get()) && !self.alive(pid.get()) {
            return SessionState::Vanished;
        }
        self.sessions
            .get(&pid.get())
            .and_then(|raw| SessionId::new(*raw))
            .map_or(SessionState::Unavailable, SessionState::Found)
    }

    async fn signal(&self, pid: ProcessId, signal: Signal) -> Result<(), SignalError> {
        self.signalled
            .lock()
            .expect("a test lock is never poisoned")
            .push((pid.get(), signal));
        if signal == Signal::Kill {
            self.table
                .lock()
                .expect("a test lock is never poisoned")
                .retain(|entry| entry.pid != pid);
        }
        Ok(())
    }

    async fn signal_group(&self, pid: ProcessId, signal: Signal) -> Result<(), SignalError> {
        self.signal(pid, signal).await
    }

    fn own_pid(&self) -> Option<ProcessId> {
        self.own.map(pid)
    }
}

/// A target that ends after it has been asked for its state `after` times.
struct Target {
    pid: Option<ProcessId>,
    after: Mutex<u32>,
    status: ExitStatus,
    killed: Mutex<bool>,
}

impl Target {
    fn ending(pid_raw: i32, after: u32, status: ExitStatus) -> Self {
        Self {
            pid: Some(pid(pid_raw)),
            after: Mutex::new(after),
            status,
            killed: Mutex::new(false),
        }
    }
}

#[async_trait]
impl SupervisedTarget for Target {
    fn pid(&self) -> Option<ProcessId> {
        self.pid
    }

    async fn ended(&mut self) -> Option<ExitStatus> {
        let mut left = self.after.lock().expect("a test lock is never poisoned");
        if *left == 0 {
            return Some(self.status);
        }
        *left -= 1;
        None
    }

    async fn kill(&mut self) {
        *self.killed.lock().expect("a test lock is never poisoned") = true;
    }

    async fn reap(&mut self) -> Option<ExitStatus> {
        Some(self.status)
    }
}

/// A machine that says yes to everything a supervisor asks of it.
#[derive(Default)]
struct Willing {
    released: Mutex<bool>,
    reported: Mutex<Vec<String>>,
    started: Mutex<Vec<(Command, TargetStart)>>,
    refuse_start: bool,
}

#[async_trait]
impl ForegroundSupervisor for Willing {
    fn detach(&self) -> Result<(), SupervisorError> {
        Ok(())
    }

    fn watch_termination(&self) -> Result<TerminationWatch, SupervisorError> {
        Ok(TerminationWatch::quiet())
    }

    fn adopt_orphans(&self) -> Result<(), SupervisorError> {
        Ok(())
    }

    async fn announce_ready(&self) -> Result<(), SupervisorError> {
        Ok(())
    }

    async fn await_release(&self) -> Result<(), SupervisorError> {
        *self.released.lock().expect("a test lock is never poisoned") = true;
        Ok(())
    }

    async fn report_launch_failure(&self, marker: &str) {
        self.reported
            .lock()
            .expect("a test lock is never poisoned")
            .push(marker.to_owned());
    }

    async fn start_target(
        &self,
        command: Command,
        start: TargetStart,
    ) -> Result<Box<dyn SupervisedTarget>, trogonai_harness_host::ProcessError> {
        self.started
            .lock()
            .expect("a test lock is never poisoned")
            .push((command.clone(), start));
        if self.refuse_start {
            return Err(trogonai_harness_host::ProcessError::NotFound(command.program));
        }
        Ok(Box::new(Target::ending(2, 0, ExitStatus::Code(0))))
    }

    fn end(&self, _exit: SupervisorExit) {}
}

fn seams<'run>(
    host: &'run Willing,
    lineage: &'run Machine,
    clock: &'run FixedClock,
    timer: &'run FixedTimer,
    tracer: &'run Tracer,
    target_os: TargetOs,
) -> SupervisorSeams<'run> {
    SupervisorSeams {
        host,
        lineage,
        clock,
        timer,
        tracer,
        target_os,
    }
}

#[test]
fn a_command_that_finished_on_its_own_takes_what_it_started_with_it() {
    let machine = Machine::running(vec![entry(2, Some(1)), entry(3, Some(2))], 1);
    let host = Willing::default();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let tracer = Tracer::disabled();
    let mut target = Target::ending(2, 0, ExitStatus::Code(0));

    let status = block_on(supervise(
        &mut target,
        &TerminationWatch::quiet(),
        &seams(&host, &machine, &clock, &timer, &tracer, TargetOs::Linux),
    ))
    .expect("a readable process table");

    assert_eq!(status, Some(ExitStatus::Code(0)));
    assert!(machine.seen().contains(&(3, Signal::Kill)));
}

fn finished_on_its_own(machine: &Machine) -> Option<ExitStatus> {
    let host = Willing::default();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let tracer = Tracer::disabled();
    let mut target = Target::ending(2, 0, ExitStatus::Code(0));

    block_on(supervise(
        &mut target,
        &TerminationWatch::quiet(),
        &seams(&host, machine, &clock, &timer, &tracer, TargetOs::Linux),
    ))
    .expect("a readable process table")
}

#[test]
fn natural_command_completion_keeps_a_daemon_that_detached_after_setsid() {
    let machine = Machine::running(vec![entry(2, Some(1)), entry(3, Some(2)), entry(4, Some(2))], 1).in_sessions(&[
        (1, 1),
        (2, 1),
        (3, 3),
        (4, 1),
    ]);

    let status = finished_on_its_own(&machine);

    assert_eq!(status, Some(ExitStatus::Code(0)));
    assert!(machine.alive(3), "the daemon that left the session survived");
    assert!(!machine.seen().iter().any(|(pid, _)| *pid == 3));
    assert!(machine.seen().contains(&(4, Signal::Kill)));
}

#[test]
fn natural_command_completion_keeps_a_double_forked_daemon_and_its_children() {
    let machine = Machine::running(
        vec![
            entry(2, Some(1)),
            ProcessEntry {
                parent_identity: Some(ProcessIdentity::StartedAt(2)),
                ..entry(5, Some(1))
            },
            entry(6, Some(5)),
        ],
        1,
    )
    .in_sessions(&[(1, 1), (2, 1), (5, 5), (6, 5)]);

    let status = finished_on_its_own(&machine);

    assert_eq!(status, Some(ExitStatus::Code(0)));
    assert!(machine.alive(5), "the double-forked daemon survived");
    assert!(machine.alive(6), "the daemon's own child survived");
}

#[test]
fn natural_command_completion_stops_a_same_session_process_that_left_the_process_group() {
    let machine =
        Machine::running(vec![entry(2, Some(1)), entry(7, Some(2))], 1).in_sessions(&[(1, 1), (2, 1), (7, 1)]);

    finished_on_its_own(&machine);

    assert!(machine.seen().contains(&(7, Signal::Kill)));
    assert!(!machine.alive(7));
}

#[test]
fn a_run_the_person_stopped_still_stops_a_daemon_that_detached() {
    let machine =
        Machine::running(vec![entry(2, Some(1)), entry(3, Some(2))], 1).in_sessions(&[(1, 1), (2, 1), (3, 3)]);
    let host = Willing::default();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let tracer = Tracer::disabled();
    let mut target = Target::ending(2, 4, ExitStatus::Signal(15));

    block_on(supervise(
        &mut target,
        &TerminationWatch::raised(),
        &seams(&host, &machine, &clock, &timer, &tracer, TargetOs::Linux),
    ))
    .expect("a readable process table");

    assert!(machine.seen().contains(&(3, Signal::Terminate)));
    assert!(!machine.alive(3), "cancellation spares no daemon");
}

#[test]
fn a_command_nobody_asked_to_stop_is_never_asked_to_stop() {
    let machine = Machine::running(vec![entry(2, Some(1))], 1);
    let host = Willing::default();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let tracer = Tracer::disabled();
    let mut target = Target::ending(2, 0, ExitStatus::Code(0));

    block_on(supervise(
        &mut target,
        &TerminationWatch::quiet(),
        &seams(&host, &machine, &clock, &timer, &tracer, TargetOs::Linux),
    ))
    .expect("a readable process table");

    assert!(machine.seen().iter().all(|(_, signal)| *signal != Signal::Terminate));
}

#[test]
fn a_run_the_person_stopped_asks_politely_before_it_insists() {
    let machine = Machine::running(vec![entry(2, Some(1)), entry(9, Some(2))], 1);
    let host = Willing::default();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let tracer = Tracer::disabled();
    let mut target = Target::ending(2, 4, ExitStatus::Signal(15));

    let status = block_on(supervise(
        &mut target,
        &TerminationWatch::raised(),
        &seams(&host, &machine, &clock, &timer, &tracer, TargetOs::Linux),
    ))
    .expect("a readable process table");

    assert_eq!(status, Some(ExitStatus::Signal(15)));
    let seen = machine.seen();
    let first_terminate = seen
        .iter()
        .position(|(_, signal)| *signal == Signal::Terminate)
        .expect("the tree was asked to stop");
    let first_kill = seen
        .iter()
        .position(|(_, signal)| *signal == Signal::Kill)
        .expect("the tree was eventually killed");
    assert!(first_terminate < first_kill);
}

#[test]
fn the_group_the_supervisor_is_in_is_left_for_whoever_signalled_it() {
    let machine = Machine::running(vec![entry(2, Some(1)), entry(1, None)], 2);
    let host = Willing::default();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let tracer = Tracer::disabled();
    let mut target = Target::ending(2, 2, ExitStatus::Signal(15));

    block_on(supervise(
        &mut target,
        &TerminationWatch::raised(),
        &seams(&host, &machine, &clock, &timer, &tracer, TargetOs::Linux),
    ))
    .expect("a readable process table");

    assert!(
        !machine.seen().contains(&(2, Signal::Terminate)),
        "the supervisor's own group was asked to stop"
    );
}

#[test]
fn a_target_held_still_so_its_group_could_be_read_is_let_go() {
    let machine = Machine::running(vec![entry(2, Some(1))], 1);
    let host = Willing::default();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let tracer = Tracer::disabled();
    let mut target = Target::ending(2, 0, ExitStatus::Code(0));

    block_on(supervise(
        &mut target,
        &TerminationWatch::quiet(),
        &seams(&host, &machine, &clock, &timer, &tracer, TargetOs::MacOs),
    ))
    .expect("a readable process table");

    assert!(machine.seen().contains(&(2, Signal::Continue)));
}

#[test]
fn a_machine_whose_processes_cannot_be_read_cannot_be_supervised() {
    let machine = Machine {
        unreadable: true,
        own: Some(1),
        ..Machine::default()
    };
    let host = Willing::default();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let tracer = Tracer::disabled();
    let mut target = Target::ending(2, 0, ExitStatus::Code(0));

    let outcome = block_on(supervise(
        &mut target,
        &TerminationWatch::quiet(),
        &seams(&host, &machine, &clock, &timer, &tracer, TargetOs::Linux),
    ));

    assert_eq!(outcome, Err(BootstrapError::Unfollowable));
}

#[test]
fn arguments_that_name_no_command_are_not_a_supervisor_invocation() {
    assert!(!is_foreground_session_invocation(&[String::from("run")]));
    assert!(is_foreground_session_invocation(&[String::from(
        FOREGROUND_SESSION_TOKEN
    )]));
}

#[test]
fn a_supervisor_is_released_before_its_target_is_started() {
    let machine = Machine::running(vec![entry(2, Some(1))], 1);
    let host = Willing::default();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let tracer = Tracer::disabled();
    let args = [
        String::from(FOREGROUND_SESSION_TOKEN),
        String::from("00ff"),
        String::from("sleep"),
        String::from("1"),
    ];

    let exit = block_on(run_foreground_session_bootstrap(
        &args,
        Some("/tmp"),
        seams(&host, &machine, &clock, &timer, &tracer, TargetOs::Linux),
    ))
    .expect("a supervisor invocation");

    assert_eq!(exit, SupervisorExit::Code(0));
    assert!(*host.released.lock().expect("a test lock is never poisoned"));
    let started = host.started.lock().expect("a test lock is never poisoned");
    let (command, start) = started.first().expect("the target was started");
    assert_eq!(command.program, "sleep");
    assert_eq!(command.args, vec![String::from("1")]);
    assert_eq!(*start, TargetStart::Running);
}

#[test]
fn a_target_is_told_trogonai_is_the_agent_running_it() {
    let machine = Machine::running(vec![entry(2, Some(1))], 1);
    let host = Willing::default();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let tracer = Tracer::disabled();
    let args = [
        String::from(FOREGROUND_SESSION_TOKEN),
        String::from("00ff"),
        String::from("env"),
    ];

    block_on(run_foreground_session_bootstrap(
        &args,
        Some("/tmp"),
        seams(&host, &machine, &clock, &timer, &tracer, TargetOs::Linux),
    ))
    .expect("a supervisor invocation");

    let started = host.started.lock().expect("a test lock is never poisoned");
    let (command, _) = started.first().expect("the target was started");
    assert_eq!(command.parent_environment, ParentEnvironment::Kept);
    assert_eq!(command.env.get("AI_AGENT").map(String::as_str), Some("trogonai-agent"));
}

#[test]
fn a_target_that_never_started_is_reported_where_only_the_parent_can_read_it() {
    let machine = Machine::running(Vec::new(), 1);
    let host = Willing {
        refuse_start: true,
        ..Willing::default()
    };
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let tracer = Tracer::disabled();
    let args = [
        String::from(FOREGROUND_SESSION_TOKEN),
        String::from("beadfeed"),
        String::from("nowhere"),
    ];

    let exit = block_on(run_foreground_session_bootstrap(
        &args,
        None,
        seams(&host, &machine, &clock, &timer, &tracer, TargetOs::Linux),
    ))
    .expect("a supervisor invocation");

    assert_eq!(exit, SupervisorExit::Code(LAUNCH_FAILURE_EXIT_CODE));
    let reported = host.reported.lock().expect("a test lock is never poisoned");
    let line = reported.first().expect("the failure was reported");
    assert!(line.starts_with(LAUNCH_FAILURE_PREFIX));
    assert!(line.contains("beadfeed:"));
    assert!(line.ends_with('\n'));
}

#[test]
fn a_supervisor_started_on_a_machine_that_cannot_start_a_target_says_so_by_exit_code() {
    assert_eq!(SupervisorExit::of(None), SupervisorExit::Code(127));
    assert_eq!(SupervisorExit::of(Some(ExitStatus::Code(3))), SupervisorExit::Code(3));
    assert_eq!(
        SupervisorExit::of(Some(ExitStatus::Signal(9))),
        SupervisorExit::Reraise(9)
    );
    assert_eq!(SupervisorExit::Reraise(9).code(), 137);
}

fn marker(nonce: &str) -> String {
    format!("{LAUNCH_FAILURE_PREFIX}{nonce}:")
}

#[test]
fn a_command_that_writes_its_own_complaint_has_it_passed_straight_on() {
    let mut probe = LaunchFailureProbe::watching_for("00ff");
    let mut passthrough = Vec::new();
    probe.append(b"error: no such file\n", &mut passthrough);
    assert_eq!(passthrough, b"error: no such file\n");
    assert_eq!(probe.launch_error(Some(ExitStatus::Code(125))), None);
}

#[test]
fn a_marker_split_across_two_writes_is_still_a_marker() {
    let text = format!("{}FileNotFound\n", marker("00ff"));
    let bytes = text.as_bytes();
    let mut probe = LaunchFailureProbe::watching_for("00ff");
    let mut passthrough = Vec::new();
    for chunk in bytes.chunks(3) {
        probe.append(chunk, &mut passthrough);
    }

    assert!(passthrough.is_empty());
    assert_eq!(
        probe.launch_error(Some(ExitStatus::Code(125))),
        Some(ForegroundLaunchError::Named(String::from("FileNotFound")))
    );
}

#[test]
fn a_marker_the_run_did_not_make_up_is_the_commands_own_output() {
    let text = format!("{}FileNotFound\n", marker("cafe"));
    let mut probe = LaunchFailureProbe::watching_for("00ff");
    let mut passthrough = Vec::new();
    probe.append(text.as_bytes(), &mut passthrough);

    assert_eq!(passthrough, text.as_bytes());
    assert_eq!(probe.launch_error(Some(ExitStatus::Code(125))), None);
}

#[test]
fn a_command_that_stopped_partway_through_the_marker_still_wrote_those_bytes() {
    let mut probe = LaunchFailureProbe::watching_for("00ff");
    let mut passthrough = Vec::new();
    probe.append(&LAUNCH_FAILURE_PREFIX.as_bytes()[..4], &mut passthrough);
    assert!(passthrough.is_empty());

    probe.flush(&mut passthrough);
    assert_eq!(passthrough, &LAUNCH_FAILURE_PREFIX.as_bytes()[..4]);
}

#[test]
fn an_exit_code_a_command_chose_for_itself_is_not_a_launch_failure() {
    let text = format!("{}FileNotFound\n", marker("00ff"));
    let mut probe = LaunchFailureProbe::watching_for("00ff");
    probe.append(text.as_bytes(), &mut Vec::new());

    assert_eq!(probe.launch_error(Some(ExitStatus::Code(0))), None);
    assert_eq!(probe.launch_error(Some(ExitStatus::Signal(9))), None);
}

#[test]
fn a_reason_longer_than_a_reason_can_be_is_no_reason_at_all() {
    let text = format!("{}{}\n", marker("00ff"), "x".repeat(200));
    let mut probe = LaunchFailureProbe::watching_for("00ff");
    probe.append(text.as_bytes(), &mut Vec::new());

    assert_eq!(
        probe.launch_error(Some(ExitStatus::Code(125))),
        Some(ForegroundLaunchError::Unexplained)
    );
}

#[test]
fn a_supervisor_that_wrote_the_marker_and_no_reason_says_it_failed_anyway() {
    let mut probe = LaunchFailureProbe::watching_for("00ff");
    probe.append(marker("00ff").as_bytes(), &mut Vec::new());

    assert_eq!(
        probe.launch_error(Some(ExitStatus::Code(125))),
        Some(ForegroundLaunchError::Unexplained)
    );
}

#[test]
fn output_after_a_marker_that_did_not_match_is_not_lost() {
    let mut probe = LaunchFailureProbe::watching_for("00ff");
    let mut passthrough = Vec::new();
    let mut bytes = LAUNCH_FAILURE_PREFIX.as_bytes()[..3].to_vec();
    bytes.extend_from_slice(b"zzz and the rest");
    probe.append(&bytes, &mut passthrough);

    assert_eq!(passthrough, bytes);
}
