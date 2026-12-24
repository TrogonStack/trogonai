use super::*;
use trogonai_harness_types::process_token::ProcessInstanceToken;

#[derive(Clone, Copy, PartialEq, Eq)]
struct ChildObjectKey(usize);

impl ChildObjectKey {
    fn of(child: &std::process::Child) -> Self {
        Self(std::ptr::from_ref(child).addr())
    }
}

struct State {
    root: ProcessId,
    token: ProcessInstanceToken,
    started: Instant,
    asked_completed: AtomicBool,
    before_count: std::sync::atomic::AtomicUsize,
    completed_count: std::sync::atomic::AtomicUsize,
    dropped: std::sync::atomic::AtomicUsize,
    events: Mutex<Vec<serde_json::Value>>,
    poll_reap: OnceLock<serde_json::Value>,
    child_key: OnceLock<ChildObjectKey>,
}

static ACTIVE: OnceLock<Mutex<Option<Arc<State>>>> = OnceLock::new();

pub(crate) struct BeforeCall {
    state: Arc<State>,
    signal: Signal,
    query_started_ns: u128,
    query_ended_ns: u128,
    proof: serde_json::Value,
}

fn nonreaping_child_state(leader: rustix::process::Pid) -> serde_json::Value {
    match rustix::process::waitid(
        rustix::process::WaitId::Pid(leader),
        rustix::process::WaitIdOptions::EXITED
            | rustix::process::WaitIdOptions::NOHANG
            | rustix::process::WaitIdOptions::NOWAIT,
    ) {
        Err(Errno::CHILD) => serde_json::json!({"kind":"ECHILD","actual_reap_proof":true}),
        Err(error) => {
            serde_json::json!({"kind":"unknown","errno":format!("{error:?}"),"actual_reap_proof":false})
        }
        Ok(None) => serde_json::json!({"kind":"no_exited_child","actual_reap_proof":false}),
        Ok(Some(status)) => {
            serde_json::json!({"kind":"unreaped_status","exited":status.exited(),
            "killed":status.killed(),"exit_status":if status.exited() {status.exit_status()} else {None},"actual_reap_proof":false})
        }
    }
}

pub(crate) fn record_poll_reap(child: &std::process::Child) {
    let Some(active) = ACTIVE.get() else { return };
    let Some(state) = active.lock().unwrap().as_ref().cloned() else {
        return;
    };
    let root = state.root;
    if child.id() != u32::try_from(root.get()).unwrap() {
        return;
    }
    if state.child_key.get() != Some(&ChildObjectKey::of(child)) {
        return;
    }
    let leader = rustix::process::Pid::from_raw(root.get()).unwrap();
    let query_started_ns = state.started.elapsed().as_nanos();
    let proof = nonreaping_child_state(leader);
    let receipt = serde_json::json!({"root_pid":root.get(),"query_started_ns":query_started_ns,
        "query_ended_ns":state.started.elapsed().as_nanos(),"proof":proof});
    if state.poll_reap.set(receipt).is_err() {
        state.dropped.fetch_add(1, Ordering::SeqCst);
    }
}

pub(crate) fn before(child: &std::process::Child, leader: rustix::process::Pid, signal: Signal) -> Option<BeforeCall> {
    let state = ACTIVE.get()?.lock().unwrap().as_ref()?.clone();
    if state.root.get() != leader.as_raw_nonzero().get() {
        return None;
    }
    let key = ChildObjectKey::of(child);
    if *state.child_key.get_or_init(|| key) != key {
        return None;
    }
    state.before_count.fetch_add(1, Ordering::SeqCst);
    let query_started_ns = state.started.elapsed().as_nanos();
    let proof = nonreaping_child_state(leader);
    let query_ended_ns = state.started.elapsed().as_nanos();
    Some(BeforeCall {
        state,
        signal,
        query_started_ns,
        query_ended_ns,
        proof,
    })
}

pub(crate) fn after(observed: Option<BeforeCall>, result: &Result<(), Errno>) {
    let Some(observed) = observed else { return };
    let state = &observed.state;
    state.completed_count.fetch_add(1, Ordering::SeqCst);
    let asked = observed.signal == Signal::TERM && result.is_ok() && observed.proof["kind"] == "no_exited_child";
    let mut events = state.events.lock().unwrap();
    if events.len() < 16 {
        events.push(serde_json::json!({"root_pid":state.root.get(),"root_instance":state.token.as_str(),
            "signal":if observed.signal==Signal::TERM { "TERM" } else { "KILL" },
            "same_original_child":true,"query_started_ns":observed.query_started_ns,"query_ended_ns":observed.query_ended_ns,
            "before_actual_syscall":observed.proof,"call_ok":result.is_ok(),"actual_result":format!("{result:?}"),
            "syscall_returned_ns":state.started.elapsed().as_nanos()}));
    } else {
        state.dropped.fetch_add(1, Ordering::SeqCst);
    }
    drop(events);
    if asked {
        state.asked_completed.store(true, Ordering::Release);
    }
}

pub(crate) struct Scope {
    state: Arc<State>,
}

impl Scope {
    pub(crate) fn new(root: ProcessId, token: ProcessInstanceToken) -> Self {
        let state = Arc::new(State {
            root,
            token,
            started: Instant::now(),
            asked_completed: AtomicBool::new(false),
            before_count: std::sync::atomic::AtomicUsize::new(0),
            completed_count: std::sync::atomic::AtomicUsize::new(0),
            dropped: std::sync::atomic::AtomicUsize::new(0),
            events: Mutex::new(Vec::new()),
            poll_reap: OnceLock::new(),
            child_key: OnceLock::new(),
        });
        let mut active = ACTIVE.get_or_init(|| Mutex::new(None)).lock().unwrap();
        assert!(active.is_none(), "one explicitly scoped group-order observer");
        *active = Some(state.clone());
        Self { state }
    }

    pub(crate) fn asked_completed(&self) -> bool {
        self.state.asked_completed.load(Ordering::Acquire)
    }

    pub(crate) fn finish(self) -> serde_json::Value {
        serde_json::json!({"events":self.state.events.lock().unwrap().clone(),"record_limit":16,
            "before_count":self.state.before_count.load(Ordering::SeqCst),
            "completed_count":self.state.completed_count.load(Ordering::SeqCst),
            "dropped":self.state.dropped.load(Ordering::SeqCst),
            "actual_poll_reap":self.state.poll_reap.get().cloned()})
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        if let Some(active) = ACTIVE.get() {
            let mut active = active.lock().unwrap();
            if active.as_ref().is_some_and(|state| Arc::ptr_eq(state, &self.state)) {
                active.take();
            }
        }
    }
}
