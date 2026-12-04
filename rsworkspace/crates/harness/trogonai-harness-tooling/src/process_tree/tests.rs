use std::collections::HashMap;
use std::sync::Mutex;

use async_trait::async_trait;
use futures_executor::block_on;

use trogonai_harness_host::SessionState;

use super::*;

fn pid(raw: i32) -> ProcessId {
    ProcessId::new(raw).expect("a static process id")
}

fn group(raw: i32) -> ProcessGroupId {
    ProcessGroupId::new(raw).expect("a static group id")
}

fn session(raw: i32) -> SessionId {
    SessionId::new(raw).expect("a static session id")
}

fn entry(raw: i32, parent: Option<i32>, ticks: u64) -> ProcessEntry {
    ProcessEntry {
        pid: pid(raw),
        parent: parent.map(pid),
        identity: ProcessIdentity::StartedAt(ticks),
        parent_identity: None,
    }
}

fn orphan(raw: i32, parent_ticks: u64, ticks: u64) -> ProcessEntry {
    ProcessEntry {
        pid: pid(raw),
        parent: Some(pid(1)),
        identity: ProcessIdentity::StartedAt(ticks),
        parent_identity: Some(ProcessIdentity::StartedAt(parent_ticks)),
    }
}

#[derive(Default)]
struct Machine {
    table: Vec<ProcessEntry>,
    unreadable: bool,
    groups: HashMap<i32, ProcessGroupState>,
    sessions: HashMap<i32, SessionState>,
    refuses: HashMap<i32, SignalError>,
    signalled: Mutex<Vec<(i32, Signal)>>,
}

impl Machine {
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

    fn in_session(mut self, pid: i32, state: SessionState) -> Self {
        self.sessions.insert(pid, state);
        self
    }

    fn refusing(mut self, pid: i32, error: SignalError) -> Self {
        self.refuses.insert(pid, error);
        self
    }
}

#[async_trait]
impl ProcessLineage for Machine {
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
            .unwrap_or(ProcessGroupState::Found(group(pid.get() + 100)))
    }

    async fn session(&self, pid: ProcessId) -> SessionState {
        self.sessions
            .get(&pid.get())
            .copied()
            .unwrap_or(SessionState::Found(session(pid.get())))
    }

    async fn signal(&self, pid: ProcessId, signal: Signal) -> Result<(), SignalError> {
        if let Some(error) = self.refuses.get(&pid.get()) {
            return Err(error.clone());
        }
        self.signalled
            .lock()
            .expect("a test lock is never poisoned")
            .push((pid.get(), signal));
        Ok(())
    }

    async fn signal_group(&self, pid: ProcessId, signal: Signal) -> Result<(), SignalError> {
        self.signal(pid, signal).await
    }

    fn own_pid(&self) -> Option<ProcessId> {
        Some(pid(9))
    }
}

fn followed(machine: &Machine, root: i32) -> ProcessTree {
    let mut tree = ProcessTree::new();
    block_on(tree.follow(machine, pid(root))).expect("a readable machine");
    tree
}

#[test]
fn a_run_is_followed_down_to_the_processes_it_never_started_itself() {
    let machine = Machine::running(vec![
        entry(10, Some(1), 100),
        entry(11, Some(10), 101),
        entry(12, Some(11), 102),
        entry(13, Some(999), 103),
    ]);

    let tree = followed(&machine, 10);

    assert_eq!(tree.len(), 3);
    block_on(tree.signal(&machine, Signal::Terminate, None));
    let signalled = machine.signalled.lock().expect("a test lock is never poisoned");
    assert_eq!(
        *signalled,
        vec![
            (12, Signal::Terminate),
            (11, Signal::Terminate),
            (10, Signal::Terminate),
        ]
    );
}

#[test]
fn a_number_that_came_back_around_is_not_the_process_that_had_it() {
    let started = Machine::running(vec![entry(10, Some(1), 100), entry(11, Some(10), 101)]);
    let tree = followed(&started, 10);

    let later = Machine::running(vec![entry(10, Some(1), 100), entry(11, Some(1), 555)]);
    block_on(tree.signal(&later, Signal::Kill, None));

    assert_eq!(
        *later.signalled.lock().expect("a test lock is never poisoned"),
        vec![(10, Signal::Stop), (10, Signal::Kill)]
    );
}

#[test]
fn a_second_walk_over_a_root_that_was_replaced_adopts_nothing_new() {
    let started = Machine::running(vec![entry(10, Some(1), 100), entry(11, Some(10), 101)]);
    let mut tree = followed(&started, 10);

    let replaced = Machine::running(vec![entry(10, Some(1), 900), entry(12, Some(10), 902)]);
    block_on(tree.follow(&replaced, pid(10))).expect("a readable machine");

    assert_eq!(tree.len(), 2);
}

#[test]
fn a_process_that_kept_its_number_and_restarted_is_followed_as_the_new_one() {
    let started = Machine::running(vec![entry(10, Some(1), 100), entry(11, Some(10), 101)]);
    let mut tree = followed(&started, 10);

    let restarted = Machine::running(vec![entry(10, Some(1), 100), entry(11, Some(10), 777)]);
    block_on(tree.follow(&restarted, pid(10))).expect("a readable machine");
    block_on(tree.signal(&restarted, Signal::Kill, None));

    assert_eq!(
        *restarted.signalled.lock().expect("a test lock is never poisoned"),
        vec![
            (10, Signal::Stop),
            (11, Signal::Stop),
            (11, Signal::Kill),
            (10, Signal::Kill),
        ]
    );
}

#[test]
fn a_kill_stops_every_process_parents_first_before_killing_any() {
    let machine = Machine::running(vec![
        entry(60, Some(1), 60),
        entry(61, Some(60), 61),
        entry(62, Some(61), 62),
    ]);
    let tree = followed(&machine, 60);

    block_on(tree.signal(&machine, Signal::Kill, None));

    assert_eq!(
        *machine.signalled.lock().expect("a test lock is never poisoned"),
        vec![
            (60, Signal::Stop),
            (61, Signal::Stop),
            (62, Signal::Stop),
            (62, Signal::Kill),
            (61, Signal::Kill),
            (60, Signal::Kill),
        ]
    );
}

#[test]
fn a_signal_other_than_kill_is_sent_once_without_a_stop_pass() {
    let machine = Machine::running(vec![entry(60, Some(1), 60), entry(61, Some(60), 61)]);
    let tree = followed(&machine, 60);

    block_on(tree.signal(&machine, Signal::Terminate, None));

    assert_eq!(
        *machine.signalled.lock().expect("a test lock is never poisoned"),
        vec![(61, Signal::Terminate), (60, Signal::Terminate)]
    );
}

#[test]
fn a_second_root_joins_the_tree_without_displacing_the_first() {
    let machine = Machine::running(vec![
        entry(10, Some(1), 100),
        entry(11, Some(10), 101),
        entry(20, Some(1), 200),
        entry(21, Some(20), 201),
    ]);
    let mut tree = followed(&machine, 10);

    block_on(tree.follow_also(&machine, pid(20))).expect("a readable machine");

    assert_eq!(tree.len(), 3);
    block_on(tree.signal(&machine, Signal::Terminate, None));
    let signalled = machine.signalled.lock().expect("a test lock is never poisoned");
    assert!(signalled.contains(&(21, Signal::Terminate)));
    assert!(signalled.contains(&(11, Signal::Terminate)));
    assert!(!signalled.contains(&(20, Signal::Terminate)));
}

#[test]
fn a_second_root_that_is_not_running_is_not_followed() {
    let machine = Machine::running(vec![entry(10, Some(1), 100)]);
    let mut tree = followed(&machine, 10);

    block_on(tree.follow_also(&machine, pid(77))).expect("a readable machine");

    assert_eq!(tree.len(), 1);
}

#[test]
fn a_grandchild_handed_upward_is_still_found_by_who_started_it() {
    let machine = Machine::running(vec![
        entry(10, Some(1), 100),
        entry(11, Some(10), 101),
        orphan(12, 101, 102),
        orphan(13, 102, 103),
        orphan(14, 909, 104),
    ]);
    let mut tree = followed(&machine, 10);

    block_on(tree.follow_orphaned(&machine)).expect("a readable machine");

    assert_eq!(tree.len(), 4);
    block_on(tree.signal(&machine, Signal::Kill, None));
    let signalled = machine.signalled.lock().expect("a test lock is never poisoned");
    assert!(signalled.contains(&(13, Signal::Kill)));
    assert!(!signalled.contains(&(14, Signal::Kill)));
}

#[test]
fn a_run_whose_root_already_exited_is_still_walked_through_its_orphans() {
    let machine = Machine::running(vec![entry(10, Some(1), 100), entry(11, Some(10), 101)]);
    let mut tree = followed(&machine, 10);

    let after = Machine::running(vec![orphan(11, 100, 101), orphan(12, 101, 102)]);
    block_on(tree.follow(&after, pid(10))).expect("a readable machine");

    assert_eq!(tree.len(), 3);
}

#[test]
fn a_group_that_was_given_time_to_stop_cleanly_is_left_alone() {
    let machine = Machine::running(vec![
        entry(10, Some(1), 100),
        entry(11, Some(10), 101),
        entry(12, Some(10), 102),
    ])
    .grouped(10, ProcessGroupState::Found(group(41)))
    .grouped(11, ProcessGroupState::Found(group(41)))
    .grouped(12, ProcessGroupState::Found(group(77)));
    let tree = followed(&machine, 10);

    let summary = block_on(tree.signal(&machine, Signal::Terminate, Some(group(41))));

    assert_eq!(summary.delivered, 1);
    assert!(!summary.incomplete);
    assert_eq!(
        *machine.signalled.lock().expect("a test lock is never poisoned"),
        vec![(12, Signal::Terminate)]
    );
}

#[test]
fn a_process_whose_group_cannot_be_read_is_not_signalled_on_a_guess() {
    let machine = Machine::running(vec![entry(10, Some(1), 100), entry(11, Some(10), 101)])
        .grouped(11, ProcessGroupState::Unavailable);
    let tree = followed(&machine, 10);

    let summary = block_on(tree.signal(&machine, Signal::Kill, Some(group(41))));

    assert_eq!(summary.delivered, 1);
    assert!(summary.incomplete);
}

#[test]
fn a_process_that_exited_between_the_reading_and_the_signal_is_not_a_shortfall() {
    let machine = Machine::running(vec![entry(10, Some(1), 100), entry(11, Some(10), 101)])
        .grouped(11, ProcessGroupState::Vanished)
        .refusing(10, SignalError::Vanished);
    let tree = followed(&machine, 10);

    let summary = block_on(tree.signal(&machine, Signal::Kill, None));

    assert_eq!(summary.delivered, 0);
    assert!(!summary.incomplete);
}

#[test]
fn a_signal_the_machine_would_not_send_leaves_the_job_unfinished() {
    let machine = Machine::running(vec![entry(10, Some(1), 100), entry(11, Some(10), 101)])
        .refusing(11, SignalError::Refused(String::from("PermissionDenied")));
    let tree = followed(&machine, 10);

    let summary = block_on(tree.signal(&machine, Signal::Kill, None));

    assert_eq!(summary.delivered, 1);
    assert!(summary.incomplete);
}

#[test]
fn a_machine_that_will_not_say_what_is_running_leaves_the_job_unfinished() {
    let machine = Machine::running(vec![entry(10, Some(1), 100)]);
    let tree = followed(&machine, 10);

    let unreadable = Machine {
        unreadable: true,
        ..Machine::default()
    };
    let summary = block_on(tree.signal(&unreadable, Signal::Kill, None));

    assert_eq!(summary.delivered, 0);
    assert!(summary.incomplete);
    assert!(!block_on(tree.any_alive(&unreadable)));
    assert!(matches!(
        block_on(ProcessTree::new().follow(&unreadable, pid(10))),
        Err(LineageError::Unreadable(_))
    ));
}

#[test]
fn a_tree_is_alive_while_any_one_of_it_is_still_itself() {
    let machine = Machine::running(vec![entry(10, Some(1), 100), entry(11, Some(10), 101)]);
    let tree = followed(&machine, 10);

    assert!(block_on(tree.any_alive(&machine)));
    assert!(block_on(tree.any_alive(&Machine::running(vec![entry(
        11,
        Some(1),
        101
    )]))));
    assert!(!block_on(tree.any_alive(&Machine::running(vec![entry(
        11,
        Some(1),
        999
    )]))));
    assert!(!block_on(tree.any_alive(&Machine::running(Vec::new()))));
}

#[test]
fn a_tree_following_nothing_is_empty() {
    let tree = ProcessTree::new();

    assert!(tree.is_empty());
    assert_eq!(tree.len(), 0);
    assert_eq!(
        block_on(tree.signal(&Machine::running(Vec::new()), Signal::Kill, None)),
        DeliverySummary::default()
    );
}

#[test]
fn a_start_tick_and_a_unique_id_that_read_the_same_are_not_the_same_process() {
    assert!(identity_eq(
        ProcessIdentity::StartedAt(42),
        ProcessIdentity::StartedAt(42)
    ));
    assert!(!identity_eq(
        ProcessIdentity::StartedAt(42),
        ProcessIdentity::StartedAt(43)
    ));
    assert!(!identity_eq(
        ProcessIdentity::StartedAt(42),
        ProcessIdentity::UniqueId(42)
    ));
}

#[test]
fn nothing_is_spared_when_nothing_was_asked_to_be() {
    assert!(should_signal(Some(group(41)), None));
    assert!(!should_signal(Some(group(41)), Some(group(41))));
    assert!(should_signal(Some(group(42)), Some(group(41))));
    assert!(!should_signal(None, Some(group(41))));
}

#[test]
fn natural_completion_stops_attached_processes_and_keeps_detached_daemons() {
    let command = 500;
    let mut table = vec![entry(30, Some(1), 30)];
    for raw in 31..38 {
        table.push(entry(raw, Some(30), u64::try_from(raw).expect("a positive pid")));
    }
    let started = Machine::running(table.clone());
    let tree = followed(&started, 30);

    table[5] = entry(35, Some(30), 999);
    table.remove(6);
    let machine = Machine::running(table)
        .in_session(30, SessionState::Found(session(command)))
        .in_session(32, SessionState::Found(session(command)))
        .in_session(34, SessionState::Vanished)
        .in_session(37, SessionState::Unavailable);

    let completed = block_on(tree.signal_attached(&machine, Signal::Kill, session(command)));

    assert_eq!(
        *machine.signalled.lock().expect("a test lock is never poisoned"),
        vec![
            (30, Signal::Stop),
            (32, Signal::Stop),
            (37, Signal::Stop),
            (37, Signal::Kill),
            (32, Signal::Kill),
            (30, Signal::Kill),
        ]
    );
    assert_eq!(completed.delivery.delivered, 3);
    assert_eq!(completed.kept_detached, 2);
    assert!(block_on(tree.any_attached_alive(&machine, session(command))));

    let daemons_only = Machine::running(vec![entry(31, Some(1), 31), entry(33, Some(1), 33)]);
    assert!(!block_on(tree.any_attached_alive(&daemons_only, session(command))));
}

#[test]
fn natural_completion_keeps_an_unreadable_machine_attached_and_reports_it() {
    let machine = Machine::running(vec![entry(40, Some(1), 40)]);
    let tree = followed(&machine, 40);

    let unreadable = Machine {
        unreadable: true,
        ..Machine::default()
    };
    let completed = block_on(tree.signal_attached(&unreadable, Signal::Kill, session(500)));

    assert_eq!(completed.delivery.delivered, 0);
    assert_eq!(completed.kept_detached, 0);
    assert!(completed.delivery.incomplete);
    assert!(block_on(tree.any_attached_alive(&unreadable, session(500))));
}
