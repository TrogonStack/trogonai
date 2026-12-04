use super::*;
use trogonai_harness_host::LineageError;

#[derive(Debug, Default)]
struct State {
    root: Option<ProcessEntry>,
    target: Option<ProcessEntry>,
    ordinarily_discovered: bool,
    cleanup_entries: usize,
    cleanup_active: bool,
    cleanup_finished: bool,
    injected_errors: usize,
    recovered_tables: usize,
    cached_real_exit: bool,
}

pub(super) struct Probe(Mutex<State>);

thread_local! {
    static PENDING: std::cell::RefCell<Option<Arc<Probe>>> =
        const { std::cell::RefCell::new(None) };
    static SUPERVISOR: std::cell::RefCell<Option<Arc<Probe>>> =
        const { std::cell::RefCell::new(None) };
}

fn current() -> Option<Arc<Probe>> {
    SUPERVISOR.with(|slot| slot.borrow().clone())
}

pub(super) fn take() -> Option<Arc<Probe>> {
    PENDING.with(|slot| slot.borrow_mut().take())
}

pub(super) struct SupervisorScope;

impl Drop for SupervisorScope {
    fn drop(&mut self) {
        SUPERVISOR.with(|slot| slot.borrow_mut().take());
    }
}

pub(super) fn activate(probe: Option<Arc<Probe>>) -> SupervisorScope {
    SUPERVISOR.with(|slot| {
        assert!(slot.borrow().is_none(), "no nested natural cleanup probe");
        *slot.borrow_mut() = probe;
    });
    SupervisorScope
}

pub(super) struct ArmedProbe(Arc<Probe>);

impl Drop for ArmedProbe {
    fn drop(&mut self) {
        PENDING.with(|slot| slot.borrow_mut().take());
    }
}

pub(super) fn arm() -> ArmedProbe {
    let probe = Arc::new(Probe(Mutex::new(State::default())));
    PENDING.with(|slot| {
        assert!(slot.borrow().is_none(), "no pending natural cleanup probe");
        *slot.borrow_mut() = Some(Arc::clone(&probe));
    });
    ArmedProbe(probe)
}

impl ArmedProbe {
    pub(super) fn bind(&self, root: ProcessId, target: rustix::process::Pid) {
        let table =
            crate::process_lineage::NativeProcessLineage::snapshot().expect("binding reads actual process identities");
        let root = *table
            .iter()
            .find(|entry| entry.pid == root)
            .expect("the unreleased root is alive");
        let target = *table
            .iter()
            .find(|entry| entry.pid.get() == target.as_raw_nonzero().get())
            .expect("the actual detached descendant is alive");
        assert_eq!(target.parent, Some(root.pid));
        assert_eq!(target.parent_identity, Some(root.identity));
        assert_ne!(
            rustix::process::getpgid(rustix::process::Pid::from_raw(target.pid.get()))
                .expect("the descendant group is readable")
                .as_raw_nonzero()
                .get(),
            root.pid.get()
        );
        let mut state = self.0.0.lock().expect("natural cleanup probe poisoned");
        assert!(state.target.is_none(), "bind the real child only once");
        state.root = Some(root);
        state.target = Some(target);
    }

    pub(super) fn wait_for_ordinary_discovery(&self) {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if self
                .0
                .0
                .lock()
                .expect("natural cleanup probe poisoned")
                .ordinarily_discovered
            {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "setup failed: ordinary supervisor discovery did not retain the real descendant"
            );
            thread::sleep(CLOSE_POLL_INTERVAL);
        }
    }

    pub(super) fn assert_exercised(&self) {
        let state = self.0.0.lock().expect("natural cleanup probe poisoned");
        eprintln!("natural cleanup receipt: {state:?}");
        assert!(state.ordinarily_discovered, "setup missed ordinary discovery");
        assert_eq!(state.cleanup_entries, 1, "setup missed the selected post-reap cleanup");
        assert_eq!(state.injected_errors, 1, "setup missed the single acquisition error");
        assert!(state.cleanup_finished && !state.cleanup_active);
        assert!(state.cached_real_exit, "poll must cache its actual OS exit status");
    }

    pub(super) fn assert_recovered(&self) {
        let state = self.0.0.lock().expect("natural cleanup probe poisoned");
        assert_eq!(
            state.recovered_tables, 1,
            "successful cleanup requires the fresh real validation read after the error"
        );
    }
}

pub(super) fn observed(descendants: &TerminalDescendants, table: &[ProcessEntry]) {
    let Some(probe) = current() else {
        return;
    };
    let mut state = probe.0.lock().expect("natural cleanup probe poisoned");
    let (Some(root), Some(target)) = (state.root, state.target) else {
        return;
    };
    if state.ordinarily_discovered {
        return;
    }
    let Some(live_target) = table.iter().find(|entry| same_process(entry, &target)) else {
        return;
    };
    if descendants.root == Some(root.pid)
        && table.iter().any(|entry| same_process(entry, &root))
        && live_target.parent == Some(root.pid)
        && live_target.parent_identity == Some(root.identity)
        && descendants.processes.iter().any(|entry| same_process(entry, &root))
        && descendants.processes.iter().any(|entry| same_process(entry, &target))
    {
        state.ordinarily_discovered = true;
    }
}

pub(super) struct CleanupScope(Option<Arc<Probe>>);

impl Drop for CleanupScope {
    fn drop(&mut self) {
        if thread::panicking() {
            return;
        }
        if let Some(probe) = &self.0 {
            let mut state = probe.0.lock().expect("natural cleanup probe poisoned");
            state.cleanup_active = false;
            state.cleanup_finished = true;
        }
    }
}

pub(super) fn post_reap(child: &TerminalChild, status: std::process::ExitStatus) -> CleanupScope {
    let Some(probe) = current() else {
        return CleanupScope(None);
    };
    {
        let mut state = probe.0.lock().expect("natural cleanup probe poisoned");
        assert!(state.ordinarily_discovered, "cleanup cannot manufacture discovery");
        assert_eq!(crate::process::ended(status), ExitStatus::Code(0));
        assert_eq!(child.status, None, "the real try_wait result is being processed");
        assert_eq!(
            child.descendants.root, None,
            "the root anchor was cleared after reaping"
        );
        let target = state.target.expect("the real child was bound");
        assert!(
            child
                .descendants
                .processes
                .iter()
                .any(|entry| same_process(entry, &target)),
            "ordinary discovery must still retain the exact PID and birth identity"
        );
        state.cleanup_entries += 1;
        assert_eq!(state.cleanup_entries, 1);
        state.cleanup_active = true;
    }
    CleanupScope(Some(probe))
}

pub(super) fn cached(child: &TerminalChild) {
    let Some(probe) = current() else {
        return;
    };
    let mut state = probe.0.lock().expect("natural cleanup probe poisoned");
    if state.cleanup_finished {
        assert_eq!(child.status, Some(ExitStatus::Code(0)));
        state.cached_real_exit = true;
    }
}

pub(crate) fn filter(table: Vec<ProcessEntry>) -> Result<Vec<ProcessEntry>, LineageError> {
    let Some(probe) = current() else {
        return Ok(table);
    };
    let mut state = probe.0.lock().expect("natural cleanup probe poisoned");
    if !state.cleanup_active {
        return Ok(table);
    }
    let root = state.root.expect("the real root was bound");
    let target = state.target.expect("the real child was bound");
    let live_target = table
        .iter()
        .find(|entry| same_process(entry, &target))
        .expect("the cleanup input contains the same live descendant");
    assert_ne!(
        live_target.parent,
        Some(root.pid),
        "the naturally exited root lost parentage"
    );
    assert_ne!(
        rustix::process::getpgid(rustix::process::Pid::from_raw(target.pid.get()))
            .expect("the detached group is readable")
            .as_raw_nonzero()
            .get(),
        root.pid.get()
    );
    if state.injected_errors == 0 {
        state.injected_errors = 1;
        return Err(LineageError::Unreadable(
            "scoped natural post-reap acquisition failure".to_owned(),
        ));
    }
    state.recovered_tables += 1;
    Ok(table)
}
