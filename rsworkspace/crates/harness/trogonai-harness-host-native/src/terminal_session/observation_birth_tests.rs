use super::*;

thread_local! {
    static FAIL_CONSTRUCTOR_ONCE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

struct SelectedReadFailure;

impl SelectedReadFailure {
    fn arm() -> Self {
        FAIL_CONSTRUCTOR_ONCE.with(|slot| assert!(!slot.replace(true), "one selected constructor failure"));
        Self
    }

    fn was_consumed(&self) -> bool {
        FAIL_CONSTRUCTOR_ONCE.with(|slot| !slot.get())
    }
}

impl Drop for SelectedReadFailure {
    fn drop(&mut self) {
        FAIL_CONSTRUCTOR_ONCE.with(|slot| slot.set(false));
    }
}

pub(crate) fn before_acquisition() -> Result<(), trogonai_harness_host::LineageError> {
    if FAIL_CONSTRUCTOR_ONCE.with(|slot| slot.replace(false)) {
        Err(trogonai_harness_host::LineageError::Unreadable(
            "one selected thread-local observation".to_owned(),
        ))
    } else {
        Ok(())
    }
}

fn prior_entries() -> [ProcessEntry; 2] {
    let root = ProcessEntry {
        pid: ProcessId::new(i32::MAX - 1).unwrap(),
        parent: None,
        identity: trogonai_harness_host::ProcessIdentity::StartedAt(11),
        parent_identity: None,
    };
    let child = ProcessEntry {
        pid: ProcessId::new(i32::MAX - 2).unwrap(),
        parent: Some(root.pid),
        identity: trogonai_harness_host::ProcessIdentity::StartedAt(12),
        parent_identity: Some(root.identity),
    };
    [root, child]
}

#[test]
fn failed_initial_refresh_does_not_admit_a_cache_captured_before_current_ownership() {
    let old = prior_entries();
    let snapshot = ObservedProcesses {
        at: Instant::now(),
        table: Some(old.to_vec()),
    };
    let failure = SelectedReadFailure::arm();
    let mut descendants = TerminalDescendants::new(Some(old[0].pid));
    assert!(
        failure.was_consumed(),
        "the actual constructor must hit its selected unavailable refresh"
    );
    assert!(
        descendants.processes.is_empty(),
        "constructor failure must not fabricate admission"
    );
    assert!(
        snapshot.at < Instant::now(),
        "the controlled cache was captured before construction completed"
    );
    descendants.apply_observation(&snapshot);
    println!(
        "{}",
        serde_json::json!({"scenario":"old-cache-before-ownership-after-initial-refresh-failure",
        "numeric_root":old[0].pid.get(),"cache_at_older_than_constructor_end":true,
        "retained":descendants.processes.iter().map(|entry|serde_json::json!({"pid":entry.pid.get(),
            "identity":format!("{:?}",entry.identity)})).collect::<Vec<_>>(),"failure_consumed":failure.was_consumed()})
    );
    assert!(
        descendants.processes.is_empty(),
        "a failed initial refresh must not let a pre-ownership cache admit a prior numeric-root instance or its child"
    );
}

#[test]
fn failed_initial_refresh_still_allows_a_fresh_exact_parent_observation() {
    let old = prior_entries();
    let failure = SelectedReadFailure::arm();
    let mut descendants = TerminalDescendants::new(Some(old[0].pid));
    assert!(
        failure.was_consumed(),
        "the constructor must actually exercise unavailable observation"
    );
    let current_root = ProcessEntry {
        identity: trogonai_harness_host::ProcessIdentity::StartedAt(21),
        ..old[0]
    };
    let current_child = ProcessEntry {
        identity: trogonai_harness_host::ProcessIdentity::StartedAt(22),
        parent_identity: Some(current_root.identity),
        ..old[1]
    };
    let fresh = ObservedProcesses {
        at: Instant::now(),
        table: Some(vec![current_root, current_child]),
    };
    descendants.apply_observation(&fresh);
    assert_eq!(
        descendants.processes,
        vec![current_root, current_child],
        "fresh exact-parent evidence must still admit current owned lineage after a failed constructor read"
    );
    let before = descendants.processes.clone();
    {
        let failed_refresh = SelectedReadFailure::arm();
        assert!(
            descendants.refresh().is_none(),
            "selected actual provider acquisition must fail"
        );
        assert!(
            failed_refresh.was_consumed(),
            "the actual refresh must consume its selected read fault"
        );
        assert_eq!(
            descendants.processes, before,
            "a failed provider acquisition must preserve all known owner records"
        );
    }
    descendants.apply_observation(&ObservedProcesses {
        at: Instant::now(),
        table: None,
    });
    assert_eq!(
        descendants.processes, before,
        "an unavailable observation must not erase known owner identities"
    );
}

#[test]
fn cleared_root_selector_cannot_admit_a_new_numeric_root_from_a_fresh_table() {
    let rows = prior_entries();
    let mut descendants = TerminalDescendants {
        root: None,
        processes: Vec::new(),
        observed_at: None,
    };
    descendants.apply_observation(&ObservedProcesses {
        at: Instant::now(),
        table: Some(rows.to_vec()),
    });
    assert!(
        descendants.processes.is_empty(),
        "cleared numeric discovery selector must not admit a replacement root or child"
    );
}

#[test]
fn fresh_observation_requires_the_matching_live_parent_start_identity() {
    let rows = prior_entries();
    let failure = SelectedReadFailure::arm();
    let mut descendants = TerminalDescendants::new(Some(rows[0].pid));
    assert!(failure.was_consumed());
    let current_root = ProcessEntry {
        identity: trogonai_harness_host::ProcessIdentity::StartedAt(31),
        ..rows[0]
    };
    let wrong_child = ProcessEntry {
        parent_identity: Some(rows[0].identity),
        ..rows[1]
    };
    descendants.apply_observation(&ObservedProcesses {
        at: Instant::now(),
        table: Some(vec![current_root, wrong_child]),
    });
    assert_eq!(
        descendants.processes,
        vec![current_root],
        "matching numeric parent alone must not confer descendant authority"
    );
}

#[test]
fn supervisor_discovery_does_not_apply_after_actual_reap_with_a_retained_root_identity() {
    struct OwnedState(TerminalChild);
    impl Drop for OwnedState {
        fn drop(&mut self) {
            let _ = self.0.child.kill();
            let _ = self.0.child.wait();
        }
    }
    let child = std::process::Command::new("sleep")
        .arg("60")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let pid = process_id(&child).unwrap();
    let mut owned = OwnedState(TerminalChild {
        child,
        status: None,
        descendants: TerminalDescendants {
            root: Some(pid),
            processes: Vec::new(),
            observed_at: Some(Instant::now()),
        },
    });
    let root = crate::process_lineage::NativeProcessLineage::snapshot()
        .unwrap()
        .into_iter()
        .find(|entry| entry.pid == pid)
        .expect("the real owned root must be live before the pure state control");
    owned.0.descendants.processes.push(root);
    let child_row = ProcessEntry {
        pid: ProcessId::new(i32::MAX - 1).unwrap(),
        parent: Some(root.pid),
        identity: trogonai_harness_host::ProcessIdentity::StartedAt(91),
        parent_identity: Some(root.identity),
    };
    let first = ObservedProcesses {
        at: Instant::now(),
        table: Some(vec![root, child_row]),
    };
    owned.0.apply_supervisor_observation(&first);
    assert_eq!(
        owned.0.descendants.processes,
        vec![root, child_row],
        "the exact supervisor admission body must accept fresh exact-parent rows for unreaped ownership"
    );
    let before = owned.0.descendants.processes.clone();
    let before_time = owned.0.descendants.observed_at;
    let late_child = ProcessEntry {
        pid: ProcessId::new(i32::MAX - 2).unwrap(),
        identity: trogonai_harness_host::ProcessIdentity::StartedAt(92),
        ..child_row
    };
    let historical_rows = ObservedProcesses {
        at: Instant::now(),
        table: Some(vec![root, child_row, late_child]),
    };
    assert!(
        historical_rows.at > before_time.unwrap(),
        "timestamp filtering alone must not hide this completed-ownership guard exercise"
    );
    owned.0.child.kill().unwrap();
    let status = owned.0.child.wait().unwrap();
    assert!(
        historical_rows.at < Instant::now(),
        "controlled observation was captured before the actual reap"
    );
    owned.0.status = Some(crate::process::ended(status));
    owned.0.descendants.root = None;
    let native_pid = rustix::process::Pid::from_raw(pid.get()).unwrap();
    let reaped = rustix::process::waitid(
        rustix::process::WaitId::Pid(native_pid),
        rustix::process::WaitIdOptions::EXITED
            | rustix::process::WaitIdOptions::NOHANG
            | rustix::process::WaitIdOptions::NOWAIT,
    );
    assert!(
        matches!(reaped, Err(Errno::CHILD)),
        "the real root must already be reaped; the observation does not perform it"
    );
    owned.0.apply_supervisor_observation(&historical_rows);
    assert_eq!(
        owned.0.descendants.processes, before,
        "a completed owner must reject the observation even when a retained root and matching old parent rows could admit another child"
    );
    assert_eq!(
        owned.0.descendants.observed_at, before_time,
        "completed ownership must not advance discovery state from historical rows"
    );
    println!(
        "{}",
        serde_json::json!({"scenario":"pure-supervisor-admission-after-real-reap",
        "root_pid":pid.get(),"native_reap":"ECHILD","positive_unreaped_admission":true,
        "post_reap_known_records_unchanged":true,"post_reap_timestamp_unchanged":true,
        "controlled_rows":"synthetic admission rows only, never sent to an OS signal"})
    );
}
