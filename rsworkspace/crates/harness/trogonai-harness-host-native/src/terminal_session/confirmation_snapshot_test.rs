use super::*;
use trogonai_harness_host::LineageError;

#[derive(Debug, PartialEq, Eq)]
enum Phase {
    Priming,
    BeforeConfirmation,
    LiveA,
    OmitB,
    RestoreC,
    Restored,
    PublicBeforeConfirmation,
    PublicConfirmation,
    PublicRestored,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Omission {
    Signal,
    Decision,
}

#[derive(Debug)]
pub(super) struct Probe {
    root: ProcessId,
    target: ProcessEntry,
    ancestor: Option<ProcessEntry>,
    public: bool,
    omission: Omission,
    phase: Phase,
    deadline: Option<Instant>,
    suppressed: usize,
    saw_a: bool,
    saw_b: bool,
    saw_c: bool,
    public_graph_seen: bool,
    public_hidden_reads: usize,
    public_confirmation_graph_seen: bool,
    public_prepare_read: bool,
}

thread_local! {
    static PROBE: std::cell::RefCell<Option<Arc<Mutex<Probe>>>> =
        const { std::cell::RefCell::new(None) };
}

fn current() -> Option<Arc<Mutex<Probe>>> {
    PROBE.with(|slot| slot.borrow().clone())
}

pub(super) fn take() -> Option<Arc<Mutex<Probe>>> {
    PROBE.with(|slot| slot.borrow_mut().take())
}

pub(super) struct Scope;

impl Drop for Scope {
    fn drop(&mut self) {
        PROBE.with(|slot| slot.borrow_mut().take());
    }
}

pub(super) fn activate(probe: Option<Arc<Mutex<Probe>>>) -> Scope {
    PROBE.with(|slot| {
        assert!(slot.borrow().is_none(), "the worker has no other snapshot probe");
        *slot.borrow_mut() = probe;
    });
    Scope
}

pub(super) struct ArmedProbe {
    probe: Arc<Mutex<Probe>>,
    _scope: Scope,
}

impl ArmedProbe {
    pub(super) fn assert_exercised(&self) {
        let probe = self.probe.lock().expect("snapshot probe poisoned");
        assert!(probe.suppressed >= 2, "earlier KILL reads must fail: {probe:?}");
        assert!(
            probe.saw_a && probe.saw_b && probe.saw_c,
            "A/B/C were not exercised: {probe:?}"
        );
        assert_eq!(probe.phase, Phase::Restored, "the script must restore real snapshots");
    }
}

pub(super) fn arm(root: ProcessId, target: rustix::process::Pid, omission: Omission) -> ArmedProbe {
    let table =
        crate::process_lineage::NativeProcessLineage::snapshot().expect("the real descendant identity can be read");
    let target = table
        .into_iter()
        .find(|entry| entry.pid.get() == target.as_raw_nonzero().get())
        .expect("the real detached descendant is alive");
    assert_eq!(target.parent, Some(root), "discovery must precede reparenting");
    let probe = Arc::new(Mutex::new(Probe {
        root,
        target,
        ancestor: None,
        public: false,
        omission,
        phase: Phase::Priming,
        deadline: None,
        suppressed: 0,
        saw_a: false,
        saw_b: false,
        saw_c: false,
        public_graph_seen: false,
        public_hidden_reads: 0,
        public_confirmation_graph_seen: false,
        public_prepare_read: false,
    }));
    let scope = activate(Some(Arc::clone(&probe)));
    ArmedProbe { probe, _scope: scope }
}

pub(super) fn arm_public(root: ProcessId, ancestor: ProcessId, target: ProcessId) -> ArmedProbe {
    let table = crate::process_lineage::NativeProcessLineage::snapshot()
        .expect("the real public close graph can be read before arming");
    let root_entry = table
        .iter()
        .find(|entry| entry.pid == root)
        .copied()
        .expect("the public close root is alive");
    let ancestor_entry = table
        .iter()
        .find(|entry| entry.pid == ancestor)
        .copied()
        .expect("the known live ancestor is alive");
    let target_entry = table
        .iter()
        .find(|entry| entry.pid == target)
        .copied()
        .expect("the late public child is alive");
    assert_eq!(
        ancestor_entry.parent,
        Some(root_entry.pid),
        "the known ancestor must still name the owned root"
    );
    assert_eq!(
        target_entry.parent,
        Some(ancestor_entry.pid),
        "the late public child must name the known ancestor"
    );
    assert_eq!(
        target_entry.parent_identity,
        Some(ancestor_entry.identity),
        "the late public child must carry the exact ancestor birth identity"
    );
    let probe = Arc::new(Mutex::new(Probe {
        root,
        target: target_entry,
        ancestor: Some(ancestor_entry),
        public: true,
        omission: Omission::Signal,
        phase: Phase::PublicBeforeConfirmation,
        deadline: None,
        suppressed: 0,
        saw_a: false,
        saw_b: false,
        saw_c: false,
        public_graph_seen: false,
        public_hidden_reads: 0,
        public_confirmation_graph_seen: false,
        public_prepare_read: false,
    }));
    let scope = activate(Some(Arc::clone(&probe)));
    ArmedProbe { probe, _scope: scope }
}

pub(super) fn assert_public_exercised(probe: &ArmedProbe) {
    let probe = probe.probe.lock().expect("snapshot probe poisoned");
    assert!(probe.public, "the public probe must be armed for this journey");
    assert!(
        probe.suppressed >= 2,
        "pre-confirmation KILL reads must actually be unavailable"
    );
    assert!(
        probe.public_graph_seen,
        "the real pre-confirmation table must contain ancestor and late child"
    );
    assert!(
        probe.public_hidden_reads > 0,
        "the late child must be hidden from at least one pre-confirmation acquisition"
    );
    assert!(
        probe.public_confirmation_graph_seen,
        "the real confirmation table must contain ancestor and late child"
    );
    assert_eq!(
        probe.phase,
        Phase::PublicRestored,
        "the scoped public probe must restore ordinary real reads"
    );
}

pub(super) fn prepare(child: &mut TerminalChild) {
    let Some(shared) = current() else {
        return;
    };
    {
        let mut probe = shared.lock().expect("snapshot probe poisoned");
        if probe.public {
            probe.public_prepare_read = true;
        }
    }
    let table =
        crate::process_lineage::NativeProcessLineage::snapshot().expect("priming uses a fresh, real ownership table");
    child.descendants.remember(&table);
    let mut probe = shared.lock().expect("snapshot probe poisoned");
    if probe.public {
        assert_eq!(probe.phase, Phase::PublicBeforeConfirmation);
        let ancestor = probe.ancestor.expect("public ancestor identity");
        assert!(
            table.iter().any(|entry| same_process(entry, &ancestor)),
            "the known live ancestor must remain in the pre-confirmation table"
        );
        assert!(
            child
                .descendants
                .processes
                .iter()
                .any(|entry| same_process(entry, &ancestor)),
            "the known live ancestor must remain owned at public close entry"
        );
        assert!(
            !child
                .descendants
                .processes
                .iter()
                .any(|entry| same_process(entry, &probe.target)),
            "the late child must be absent from owned descendants before confirmation"
        );
        return;
    }
    assert_eq!(child.status, None, "the owned root has not been reaped");
    assert_eq!(child.descendants.root, Some(probe.root));
    let root = table
        .iter()
        .find(|entry| entry.pid == probe.root)
        .expect("the live owned root is in the priming table");
    let target = table
        .iter()
        .find(|entry| same_process(entry, &probe.target))
        .expect("the original detached child is still alive");
    assert_eq!(target.parent, Some(root.pid));
    assert_eq!(target.parent_identity, Some(root.identity));
    assert!(
        child
            .descendants
            .processes
            .iter()
            .any(|entry| same_process(entry, target)),
        "the unchanged parent/birth checks must retain the target"
    );
    assert_ne!(
        rustix::process::getpgid(rustix::process::Pid::from_raw(target.pid.get()))
            .expect("the target group is readable")
            .as_raw_nonzero()
            .get(),
        probe.root.get(),
        "the detached target must be outside the owned root group"
    );
    probe.phase = Phase::BeforeConfirmation;
}

pub(super) fn entered(child: &TerminalChild, deadline: Instant) {
    let Some(shared) = current() else {
        return;
    };
    let mut probe = shared.lock().expect("snapshot probe poisoned");
    if probe.public {
        assert!(
            matches!(child.status, Some(ExitStatus::Signal(_))),
            "the zero-grace public root must be killed before confirmation"
        );
        assert_eq!(
            child.descendants.root, None,
            "the public root anchor must be cleared after the real root kill"
        );
        let ancestor = probe.ancestor.expect("public ancestor identity");
        assert!(
            child
                .descendants
                .processes
                .iter()
                .any(|entry| same_process(entry, &ancestor)),
            "the known ancestor must remain owned through public confirmation"
        );
        assert!(
            !child
                .descendants
                .processes
                .iter()
                .any(|entry| same_process(entry, &probe.target)),
            "the late child must still be unknown at confirmation entry"
        );
        assert_eq!(probe.phase, Phase::PublicBeforeConfirmation);
        assert!(!probe.public_confirmation_graph_seen);
        probe.phase = Phase::PublicConfirmation;
        return;
    }
    assert_eq!(child.status, Some(ExitStatus::Code(0)), "the root must exit on TERM");
    assert_eq!(child.descendants.root, None, "poll must clear the reaped root anchor");
    assert!(
        child
            .descendants
            .processes
            .iter()
            .any(|entry| same_process(entry, &probe.target)),
        "failed earlier reads must not erase ownership"
    );
    assert!(
        Instant::now() + CLOSE_POLL_INTERVAL < deadline,
        "setup exhausted the original 400ms grace before confirmation"
    );
    probe.deadline = Some(deadline);
    probe.phase = Phase::LiveA;
}

pub(super) struct Liveness;

pub(super) fn liveness() -> Liveness {
    Liveness
}

impl Drop for Liveness {
    fn drop(&mut self) {
        if thread::panicking() {
            return;
        }
        if let Some(shared) = current() {
            let mut probe = shared.lock().expect("snapshot probe poisoned");
            if probe.phase == Phase::LiveA {
                assert!(probe.saw_a, "the first liveness read must contain the target");
                probe.phase = Phase::OmitB;
            }
        }
    }
}

/// The live pid for phases that already discovered it. Other phases keep
/// the ordinary full-table read.
pub(crate) fn scripted_target() -> Option<ProcessId> {
    let shared = current()?;
    let probe = shared.lock().expect("snapshot probe poisoned");
    if probe.public {
        return None;
    }
    matches!(probe.phase, Phase::LiveA | Phase::OmitB | Phase::RestoreC).then_some(probe.target.pid)
}

pub(crate) fn before_acquisition() -> Result<(), LineageError> {
    let Some(shared) = current() else {
        return Ok(());
    };
    let mut probe = shared.lock().expect("snapshot probe poisoned");
    if probe.public {
        if probe.public_prepare_read {
            probe.public_prepare_read = false;
            return Ok(());
        }
        if probe.phase == Phase::PublicBeforeConfirmation {
            probe.suppressed += 1;
            return Err(LineageError::Unreadable(
                "scoped public pre-confirmation acquisition failure".to_owned(),
            ));
        }
        return Ok(());
    }
    if probe.phase == Phase::BeforeConfirmation {
        probe.suppressed += 1;
        return Err(LineageError::Unreadable(
            "scoped pre-confirmation acquisition failure".to_owned(),
        ));
    }
    Ok(())
}

pub(crate) fn filter(mut table: Vec<ProcessEntry>) -> Result<Vec<ProcessEntry>, LineageError> {
    let Some(shared) = current() else {
        return Ok(table);
    };
    let mut probe = shared.lock().expect("snapshot probe poisoned");
    if probe.public {
        let ancestor = probe.ancestor.expect("public ancestor identity");
        let has_ancestor = table.iter().any(|entry| same_process(entry, &ancestor));
        let has_target = table.iter().any(|entry| same_process(entry, &probe.target));
        if has_ancestor && has_target {
            let target = table
                .iter()
                .find(|entry| same_process(entry, &probe.target))
                .copied()
                .expect("the late child row");
            assert_eq!(
                target.parent,
                Some(ancestor.pid),
                "the real late child must still name its known ancestor"
            );
            assert_eq!(
                target.parent_identity,
                Some(ancestor.identity),
                "the real late child must retain its exact ancestor identity"
            );
            if probe.phase == Phase::PublicBeforeConfirmation {
                probe.public_graph_seen = true;
                probe.public_hidden_reads += 1;
                table.retain(|entry| !same_process(entry, &probe.target));
            } else if probe.phase == Phase::PublicConfirmation {
                probe.public_confirmation_graph_seen = true;
                probe.phase = Phase::PublicRestored;
            }
        }
        return Ok(table);
    }
    if matches!(probe.phase, Phase::LiveA | Phase::OmitB | Phase::RestoreC) {
        let target = table
            .iter()
            .find(|entry| same_process(entry, &probe.target))
            .expect("A/B/C require the same real, still-live descendant");
        assert_ne!(target.parent, Some(probe.root), "the child must have reparented");
        assert!(
            Instant::now() + CLOSE_POLL_INTERVAL < probe.deadline.expect("confirmation deadline"),
            "A/B/C must precede exhaustion of the original grace: {probe:?}"
        );
    }
    match probe.phase {
        Phase::LiveA => probe.saw_a = true,
        Phase::OmitB => {
            probe.saw_b = true;
            probe.phase = Phase::RestoreC;
            if probe.omission == Omission::Decision {
                return Err(LineageError::Unreadable(
                    "hold KILL validation until the omitted decision read".to_owned(),
                ));
            }
            table.retain(|entry| !same_process(entry, &probe.target));
        }
        Phase::RestoreC => {
            probe.saw_c = true;
            probe.phase = Phase::Restored;
            if probe.omission == Omission::Decision {
                table.retain(|entry| !same_process(entry, &probe.target));
            }
        }
        _ => {}
    }
    Ok(table)
}
