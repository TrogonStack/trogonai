use std::sync::Arc;

use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_text::picker_path::query_at;

use super::*;

#[derive(Debug, Default)]
struct HarnessState {
    active: bool,
    indexed: bool,
    scope_epoch: u64,
    episode: u64,
    next_revision: u64,
    raw_query: Vec<u8>,
    raw_len: usize,
    lookup_query: Vec<u8>,
    lookup_len: Option<usize>,
    at_offset: usize,
    token_start: usize,
    replace_end: usize,
    quoted: bool,
    lookup_dirty: bool,
    directory_request: Option<u64>,
    prepared: Option<(u64, u64, DirectoryCompletionStatus, Option<DirectoryCompletionRows>)>,
    presented: Option<(u64, u64, DirectoryCompletionStatus, Option<DirectoryCompletionRows>)>,
    trusted: bool,
    selection_missing: bool,
}

impl HarnessState {
    fn new() -> Self {
        Self {
            raw_query: vec![0; crate::file_index::MAX_PATH_LEN * 2 + 2],
            lookup_query: vec![0; crate::file_index::MAX_PATH_LEN],
            ..Self::default()
        }
    }

    fn reconcile(
        &mut self,
        query: Option<trogonai_harness_text::picker_path::AtPathQuery<'_>>,
        scope_epoch: u64,
        indexed: bool,
    ) -> bool {
        let Some(query) = query else {
            if !self.active {
                return false;
            }
            self.invalidate();
            return true;
        };
        let kept = query.query.len().min(self.raw_query.len());
        if self.active
            && self.scope_epoch == scope_epoch
            && self.indexed == indexed
            && self.at_offset == query.at_offset
            && self.token_start == query.token_start
            && self.replace_end == query.replace_end
            && self.quoted == query.quoted
            && self.raw_len == query.query.len()
            && self.raw_query[..kept] == query.query.as_bytes()[..kept]
        {
            return false;
        }
        let mut decoded = [0_u8; crate::file_index::MAX_PATH_LEN];
        let lookup = query
            .decoded_query(&mut decoded)
            .ok()
            .filter(|bytes| bytes.len() <= self.lookup_query.len());
        self.directory_request = None;
        self.episode = self.episode.wrapping_add(1);
        self.active = true;
        self.indexed = indexed;
        self.scope_epoch = scope_epoch;
        self.raw_query[..kept].copy_from_slice(&query.query.as_bytes()[..kept]);
        self.raw_len = query.query.len();
        self.at_offset = query.at_offset;
        self.token_start = query.token_start;
        self.replace_end = query.replace_end;
        self.quoted = query.quoted;
        self.trusted = false;
        self.selection_missing = false;
        self.lookup_len = lookup.map(str::len);
        if let Some(bytes) = lookup {
            self.lookup_query[..bytes.len()].copy_from_slice(bytes.as_bytes());
        }
        self.lookup_dirty = true;
        true
    }

    fn invalidate(&mut self) {
        self.episode = self.episode.wrapping_add(1);
        self.active = false;
        self.trusted = false;
        self.lookup_dirty = true;
        self.directory_request = None;
        self.prepared = None;
        self.presented = None;
    }

    fn retry(&mut self) {
        self.lookup_dirty = true;
    }

    fn stage(&mut self, status: DirectoryCompletionStatus, rows: Option<DirectoryCompletionRows>) {
        self.prepared = Some((self.next_revision, self.episode, status, rows));
        self.next_revision = self.next_revision.wrapping_add(1);
        self.lookup_dirty = false;
    }

    fn current(&self) -> Option<&(u64, u64, DirectoryCompletionStatus, Option<DirectoryCompletionRows>)> {
        self.presented
            .as_ref()
            .filter(|(_, episode, _, _)| *episode == self.episode)
    }

    fn selected(&self, index: usize) -> Option<&DirectoryCompletionRow> {
        if !self.trusted || self.selection_missing {
            return None;
        }
        let (_, _, status, rows) = self.current()?;
        if *status != DirectoryCompletionStatus::Ready {
            return None;
        }
        rows.as_ref()?.results().get(index)
    }

    fn view_status(&self) -> DirectoryCompletionStatus {
        if !self.active {
            return DirectoryCompletionStatus::Loading;
        }
        self.prepared
            .as_ref()
            .filter(|(_, episode, _, _)| *episode == self.episode)
            .or_else(|| self.current())
            .map_or(DirectoryCompletionStatus::Loading, |(_, _, status, _)| *status)
    }

    fn view_items(&self) -> &[DirectoryCompletionRow] {
        if !self.active {
            return &[];
        }
        let value = self
            .prepared
            .as_ref()
            .filter(|(_, episode, _, _)| *episode == self.episode)
            .or_else(|| self.current());
        value
            .and_then(|(_, _, _, rows)| rows.as_ref())
            .map_or(&[] as &[_], DirectoryCompletionRows::results)
    }

    fn acknowledge(&mut self, revision: u64, selected: Option<usize>, window: usize) {
        if !self.active {
            return;
        }
        if let Some(prepared) = self.prepared.take()
            && prepared.0 == revision
        {
            self.presented = Some(prepared);
        }
        if self.current().is_none() {
            return;
        }
        self.trusted = true;
        self.selection_missing = selected.is_none() && !self.view_items().is_empty();
        let _ = window;
    }
}

impl DirectoryCompletionBinding for HarnessState {
    fn directory_completion_eligible(&self) -> bool {
        self.active && !self.indexed
    }

    fn directory_request(&self) -> Option<u64> {
        self.directory_request
    }

    fn set_directory_request(&mut self, id: Option<u64>) {
        self.directory_request = id;
    }

    fn mark_lookup_dirty(&mut self) {
        self.lookup_dirty = true;
    }

    fn binding_identity(&self) -> DirectoryCompletionIdentity {
        DirectoryCompletionIdentity {
            episode: self.episode,
            scope_epoch: self.scope_epoch,
            at_offset: self.at_offset,
            token_start: self.token_start,
            replace_end: self.replace_end,
            quoted: self.quoted,
            raw: self.raw_query[..self.raw_len].to_vec(),
            query: self
                .lookup_len
                .map(|len| self.lookup_query[..len].to_vec())
                .unwrap_or_default(),
        }
    }

    fn stage_directory_lookup(&mut self, status: DirectoryCompletionStatus, rows: Option<DirectoryCompletionRows>) {
        self.stage(status, rows);
    }

    fn scope_epoch(&self) -> u64 {
        self.scope_epoch
    }
}

fn bind_test(state: &mut HarnessState, text: &str, epoch: u64) {
    let _ = state.reconcile(query_at(text, text.len()), epoch, false);
}

fn held_task(state: &mut HarnessState, id: u64) -> RunningTask {
    state.set_directory_request(Some(id));
    let request = DirectoryCompletionRequest::copy(id, state, "/unused", Some("/captured-home"));
    RunningTask {
        state: Arc::new(Mutex::new(TaskState {
            request,
            done: AtomicBool::new(false),
            cancel: CancelToken::new(),
            abandoned: false,
            rows: None,
            failure: None,
        })),
        thread: None,
    }
}

fn inject_rows(task: &RunningTask, rows: DirectoryCompletionRows) {
    task.state.lock().expect("task").rows = Some(rows);
}

fn inject_failure(task: &RunningTask, failure: DirectoryCompletionFailureError) {
    task.state.lock().expect("task").failure = Some(failure);
}

fn mark_done(task: &RunningTask) {
    task.state.lock().expect("task").done.store(true, Ordering::Release);
}

fn files() -> Arc<dyn FileSystem> {
    Arc::new(MemoryFileSystem::new())
}

#[test]
fn directory_completion_stale_success_and_failure_never_stage_another_occurrence() {
    for failed in [false, true] {
        let mut state = HarnessState::new();
        bind_test(&mut state, "@./a", 1);
        let task = held_task(&mut state, 1);
        if failed {
            inject_failure(&task, DirectoryCompletionFailureError::PathUnavailable);
        } else {
            inject_rows(
                &task,
                DirectoryCompletionRows::copy(&[DirectoryCompletionRowRef {
                    path: "./a",
                    kind: CandidateKind::File,
                    matched_spans: &[],
                }])
                .expect("rows"),
            );
        }
        let mut job = DirectoryCompletionJob {
            files: files(),
            task: Some(task),
            pending: None,
            next_request: 1,
            spawner: default_spawner,
        };
        bind_test(&mut state, "@./a", 2);
        bind_test(&mut state, "@./a", 1);
        mark_done(job.task.as_ref().expect("task"));
        assert!(job.harvest(&mut state, true));
        assert!(state.prepared.is_none());
        assert!(state.selected(0).is_none());
        assert!(job.task.is_none());
    }
}

#[test]
fn directory_completion_supersession_keeps_one_latest_pending_request_without_joining() {
    let mut state = HarnessState::new();
    bind_test(&mut state, "@./old", 1);
    let mut job = DirectoryCompletionJob {
        files: files(),
        task: Some(held_task(&mut state, 1)),
        pending: None,
        next_request: 2,
        spawner: default_spawner,
    };
    let old_state = Arc::clone(&job.task.as_ref().expect("old task").state);
    bind_test(&mut state, "@./b", 2);
    job.schedule(&mut state, "/root-b", Some("/home-b"));
    assert!(old_state.lock().expect("task").cancel.is_cancelled());
    assert!(!old_state.lock().expect("task").done.load(Ordering::Acquire));
    bind_test(&mut state, "@./a", 3);
    job.schedule(&mut state, "/root-a", Some("/home-a"));
    let pending = job.pending.as_ref().expect("pending");
    assert_eq!(pending.identity.scope_epoch, 3);
    assert_eq!(pending.root, "/root-a");
    assert_eq!(pending.home.as_deref(), Some("/home-a"));
    assert_eq!(std::str::from_utf8(&pending.identity.query).expect("utf8"), "./a");
    assert!(pending.identity.matches(&state, pending.id));
    state.at_offset += 1;
    assert!(!pending.identity.matches(&state, pending.id));
    state.at_offset -= 1;
    job.reconcile(&mut state, false);
    assert!(job.pending.is_none());
    assert!(state.directory_request.is_none());
    assert!(state.lookup_dirty);
    inject_failure(
        job.task.as_ref().expect("task"),
        DirectoryCompletionFailureError::PathUnavailable,
    );
    mark_done(job.task.as_ref().expect("task"));
    assert!(job.harvest(&mut state, false));
    assert_eq!(state.view_status(), DirectoryCompletionStatus::Loading);
}

#[test]
fn directory_completion_spawn_failure_releases_all_inputs() {
    fn fail_spawn(
        _: DirectoryCompletionRequest,
        _: Arc<dyn FileSystem>,
    ) -> Result<RunningTask, DirectoryCompletionSpawnError> {
        Err(DirectoryCompletionSpawnError::ThreadQuotaExceeded)
    }

    let mut state = HarnessState::new();
    bind_test(&mut state, "@./path", 1);
    let mut job = DirectoryCompletionJob {
        files: files(),
        task: None,
        pending: None,
        next_request: 1,
        spawner: fail_spawn,
    };
    job.schedule(&mut state, "/root", Some("/home"));
    assert_eq!(state.view_status(), DirectoryCompletionStatus::Unavailable);
    assert!(state.directory_request.is_none());
    assert!(job.task.is_none());
    assert!(job.pending.is_none());
}

#[test]
fn directory_completion_scheduling_failure_leaves_retry_with_a_fresh_request_id() {
    let mut state = HarnessState::new();
    bind_test(&mut state, "@./a", 1);
    let mut job = DirectoryCompletionJob::new(files());
    DirectoryCompletionJob::fail(&mut state, 1, DirectoryCompletionFailureError::OutOfMemory);
    state.set_directory_request(Some(1));
    job.schedule(&mut state, "/root", None);
    state.retry();
    assert!(state.lookup_dirty);
    assert_eq!(job.next_request_id(), 2);
}

#[test]
fn directory_completion_owned_output_stages_only_without_presenting() {
    let mut state = HarnessState::new();
    bind_test(&mut state, "@./a", 1);
    let task = held_task(&mut state, 1);
    inject_rows(
        &task,
        DirectoryCompletionRows::copy(&[DirectoryCompletionRowRef {
            path: "./alpha",
            kind: CandidateKind::File,
            matched_spans: &[MatchSpan {
                byte_start: 2,
                byte_end: 3,
            }],
        }])
        .expect("rows"),
    );
    mark_done(&task);
    let mut job = DirectoryCompletionJob {
        files: files(),
        task: Some(task),
        pending: None,
        next_request: 1,
        spawner: default_spawner,
    };
    assert!(job.harvest(&mut state, true));
    assert!(state.selected(0).is_none());
    assert!(job.task.is_none());
    assert_eq!(state.view_items()[0].path, "./alpha");
    assert_eq!(state.view_items()[0].matched_spans[0].byte_start, 2);
    state.acknowledge(state.next_revision - 1, Some(0), 0);
    assert_eq!(state.selected(0).expect("selected").path, "./alpha");
}

#[test]
fn directory_completion_harvest_copy_refusal_marks_unavailable() {
    let mut state = HarnessState::new();
    bind_test(&mut state, "@./a", 1);
    state.set_directory_request(Some(1));
    DirectoryCompletionJob::fail(&mut state, 1, DirectoryCompletionFailureError::OutOfMemory);
    assert_eq!(state.view_status(), DirectoryCompletionStatus::Unavailable);
}

#[test]
fn directory_completion_cancelled_operation_skips_unavailable_filesystem_and_joins_on_shutdown() {
    let mut state = HarnessState::new();
    bind_test(&mut state, "@./missing/", 1);
    let request = DirectoryCompletionRequest::copy(1, &state, "/unused", None);
    let shared = Arc::new(Mutex::new(TaskState {
        request,
        done: AtomicBool::new(false),
        cancel: CancelToken::new(),
        abandoned: false,
        rows: None,
        failure: None,
    }));
    shared.lock().expect("task").cancel.cancel();
    let worker_state = Arc::clone(&shared);
    let handle = thread::spawn(move || {
        let (cancel, request) = {
            let inner = worker_state.lock().expect("task");
            (inner.cancel.clone(), inner.request.clone())
        };
        let outcome = lookup_directory(&request, &files(), &cancel);
        let mut inner = worker_state.lock().expect("task");
        inner.failure = outcome.err();
        inner.done.store(true, Ordering::Release);
    });
    while !shared.lock().expect("task").done.load(Ordering::Acquire) {
        thread::yield_now();
    }
    assert_eq!(
        shared.lock().expect("task").failure,
        Some(DirectoryCompletionFailureError::Cancelled)
    );
    assert!(shared.lock().expect("task").rows.is_none());
    handle.join().expect("join");
}

#[test]
fn directory_completion_reap_starts_latest_pending_only_after_old_task_is_done() {
    let mut state = HarnessState::new();
    bind_test(&mut state, "@./old", 1);
    let mut job = DirectoryCompletionJob {
        files: files(),
        task: Some(held_task(&mut state, 1)),
        pending: None,
        next_request: 2,
        spawner: default_spawner,
    };
    bind_test(&mut state, "@./missing/", 2);
    job.schedule(&mut state, "/nonexistent-directory-completion-test-root", None);
    assert!(!job.harvest(&mut state, true));
    assert_eq!(job.task.as_ref().expect("task").request_id(), 1);
    inject_failure(
        job.task.as_ref().expect("task"),
        DirectoryCompletionFailureError::Cancelled,
    );
    mark_done(job.task.as_ref().expect("task"));
    assert!(job.harvest(&mut state, true));
    assert_eq!(job.task.as_ref().expect("task").request_id(), 2);
    assert!(job.pending.is_none());
    job.stop(&mut state);
}

#[test]
fn directory_completion_lookup_returns_matching_entry_from_a_real_directory() {
    let mut state = HarnessState::new();
    bind_test(&mut state, "@./ch", 1);
    let host = Arc::new(
        MemoryFileSystem::new()
            .with_directory("/root")
            .with_file("/root/chosen.txt", "chosen"),
    ) as Arc<dyn FileSystem>;
    let request = DirectoryCompletionRequest::copy(1, &state, "/root", None);
    let rows = lookup_directory(&request, &host, &CancelToken::new()).expect("lookup");
    assert_eq!(rows.results().len(), 1);
    assert_eq!(rows.results()[0].path, "./chosen.txt");
}

#[test]
fn directory_completion_binding_rejects_every_changed_identity_fact() {
    let mut state = HarnessState::new();
    bind_test(&mut state, "@./a", 1);
    state.set_directory_request(Some(7));
    let request = DirectoryCompletionRequest::copy(7, &state, "/unused", Some("/captured-home"));
    assert!(request.identity.matches(&state, 7));
    for field in [
        Field::Episode,
        Field::ScopeEpoch,
        Field::AtOffset,
        Field::TokenStart,
        Field::ReplaceEnd,
        Field::RawLen,
    ] {
        field.bump(&mut state);
        assert!(!request.identity.matches(&state, 7));
        field.restore(&mut state);
    }
    state.set_directory_request(Some(8));
    assert!(!request.identity.matches(&state, 7));
    state.set_directory_request(Some(7));
    state.quoted = !state.quoted;
    assert!(!request.identity.matches(&state, 7));
    state.quoted = !state.quoted;
    state.raw_query[0] = b'x';
    assert!(!request.identity.matches(&state, 7));
    assert_eq!(request.identity.raw, b"./a");
    state.raw_query[0] = b'.';
    state.lookup_query[0] = b'x';
    assert!(!request.identity.matches(&state, 7));
    assert_eq!(request.identity.query, b"./a");
    state.invalidate();
    bind_test(&mut state, "@./a", 1);
    assert!(!request.identity.matches(&state, 7));
}

#[derive(Clone, Copy)]
enum Field {
    Episode,
    ScopeEpoch,
    AtOffset,
    TokenStart,
    ReplaceEnd,
    RawLen,
}

impl Field {
    fn bump(self, state: &mut HarnessState) {
        match self {
            Self::Episode => state.episode += 1,
            Self::ScopeEpoch => state.scope_epoch += 1,
            Self::AtOffset => state.at_offset += 1,
            Self::TokenStart => state.token_start += 1,
            Self::ReplaceEnd => state.replace_end += 1,
            Self::RawLen => state.raw_len += 1,
        }
    }

    fn restore(self, state: &mut HarnessState) {
        match self {
            Self::Episode => state.episode -= 1,
            Self::ScopeEpoch => state.scope_epoch -= 1,
            Self::AtOffset => state.at_offset -= 1,
            Self::TokenStart => state.token_start -= 1,
            Self::ReplaceEnd => state.replace_end -= 1,
            Self::RawLen => state.raw_len -= 1,
        }
    }
}
