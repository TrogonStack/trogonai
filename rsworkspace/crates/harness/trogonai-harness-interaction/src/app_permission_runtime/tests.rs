use std::time::{Duration, SystemTime};

use futures_executor::block_on;

use super::*;

#[derive(Default)]
struct TestWorker {
    synced_mode: Option<PermissionMode>,
    mode_sync_count: usize,
    synced_state_mode: Option<PermissionMode>,
    synced_state_grant_count: usize,
    state_sync_count: usize,
}

impl TestWorker {
    fn sync_queued_prompt_permission_snapshot(&mut self, snapshot: PermissionSnapshot) {
        self.synced_mode = Some(snapshot.mode);
        self.mode_sync_count += 1;
    }

    fn sync_queued_prompt_permission_state(&mut self, grants: usize, snapshot: PermissionSnapshot) {
        self.synced_state_mode = Some(snapshot.mode);
        self.synced_state_grant_count = grants;
        self.state_sync_count += 1;
    }
}

#[derive(Clone, Copy)]
struct PermissionCommitSnapshot {
    engine_mode: PermissionMode,
    engine_grant_count: usize,
    synced_mode: Option<PermissionMode>,
    mode_sync_count: usize,
    synced_state_mode: Option<PermissionMode>,
    synced_state_grant_count: usize,
    state_sync_count: usize,
}

struct TestApp {
    permission_mode: PermissionMode,
    permission_state: State,
    grant_count: usize,
    worker: TestWorker,
    footer_requested: bool,
    permission_mode_preference_commit_count: usize,
    accepted_mode_commit_count: usize,
    last_preference_permission_mode: Option<PermissionMode>,
    permission_commit_snapshot: Option<PermissionCommitSnapshot>,
    yolo_acknowledgment_commit_count: usize,
    yolo_acknowledgment_commit_succeeds: bool,
}

impl Default for TestApp {
    fn default() -> Self {
        Self {
            permission_mode: PermissionMode::Auto,
            permission_state: State::default(),
            grant_count: 0,
            worker: TestWorker::default(),
            footer_requested: false,
            permission_mode_preference_commit_count: 0,
            accepted_mode_commit_count: 0,
            last_preference_permission_mode: None,
            permission_commit_snapshot: None,
            yolo_acknowledgment_commit_count: 0,
            yolo_acknowledgment_commit_succeeds: true,
        }
    }
}

#[async_trait(?Send)]
impl PermissionRuntimeApp for TestApp {
    type Error = ();

    fn permission_state(&self) -> &State {
        &self.permission_state
    }

    fn permission_state_mut(&mut self) -> &mut State {
        &mut self.permission_state
    }

    fn permission_mode(&self) -> PermissionMode {
        self.permission_mode
    }

    fn set_permission_mode(&mut self, mode: PermissionMode) {
        self.permission_mode = mode;
    }

    fn clear_permission_grants(&mut self) {
        self.grant_count = 0;
    }

    fn sync_queued_prompt_permission_snapshot(&mut self, snapshot: PermissionSnapshot) {
        self.worker.sync_queued_prompt_permission_snapshot(snapshot);
    }

    fn sync_queued_prompt_permission_state(&mut self, snapshot: PermissionSnapshot) -> Result<(), Self::Error> {
        self.worker
            .sync_queued_prompt_permission_state(self.grant_count, snapshot);
        Ok(())
    }

    fn persist_accepted_permission_mode(&mut self, mode: PermissionMode) -> Result<(), Self::Error> {
        self.accepted_mode_commit_count += usize::from(PermissionMode::ALL.contains(&mode));
        Ok(())
    }

    async fn persist_permission_mode_preference(&mut self, mode: PermissionMode) -> Result<(), Self::Error> {
        self.permission_mode_preference_commit_count += 1;
        self.last_preference_permission_mode = Some(mode);
        self.permission_commit_snapshot = Some(PermissionCommitSnapshot {
            engine_mode: self.permission_mode,
            engine_grant_count: self.grant_count,
            synced_mode: self.worker.synced_mode,
            mode_sync_count: self.worker.mode_sync_count,
            synced_state_mode: self.worker.synced_state_mode,
            synced_state_grant_count: self.worker.synced_state_grant_count,
            state_sync_count: self.worker.state_sync_count,
        });
        Ok(())
    }

    async fn persist_yolo_acknowledgment(&mut self) -> bool {
        self.yolo_acknowledgment_commit_count += 1;
        self.yolo_acknowledgment_commit_succeeds
    }

    fn request_footer_render(&mut self) {
        self.footer_requested = true;
    }
}

fn expect_persistent_mode_selection(mode: PermissionMode) {
    let mut app = TestApp::default();

    block_on(Runtime::select_mode(&mut app, mode)).expect("mode selection succeeds");

    assert_eq!(app.permission_mode, mode);
    assert_eq!(app.worker.synced_mode, Some(mode));
    assert_eq!(app.worker.mode_sync_count, 1);
    assert_eq!(app.permission_mode_preference_commit_count, 1);
    assert_eq!(app.accepted_mode_commit_count, 1);
    assert_eq!(app.last_preference_permission_mode, Some(mode));
    assert!(app.footer_requested);

    let snapshot = app
        .permission_commit_snapshot
        .expect("preference commit takes a snapshot");
    assert_eq!(snapshot.engine_mode, mode);
    assert_eq!(snapshot.engine_grant_count, 0);
    assert_eq!(snapshot.synced_mode, Some(mode));
    assert_eq!(snapshot.mode_sync_count, 1);
    assert_eq!(snapshot.synced_state_mode, None);
    assert_eq!(snapshot.state_sync_count, 0);
}

#[test]
fn select_mode_persists_each_mode_after_syncing_queued_prompts() {
    for mode in PermissionMode::ALL {
        expect_persistent_mode_selection(mode);
    }
}

#[test]
fn yolo_acknowledgment_follows_the_first_committed_warning_frame() {
    let mut app = TestApp::default();
    block_on(Runtime::select_mode(&mut app, PermissionMode::Yolo)).expect("mode selection succeeds");
    assert!(Runtime::yolo_warning_active(&app));
    assert!(!app.permission_state.yolo_acknowledged);

    block_on(Runtime::note_frame_committed(&mut app, 100, false));
    assert_eq!(app.yolo_acknowledgment_commit_count, 0);
    assert!(!app.permission_state.yolo_acknowledgment_attempted);

    block_on(Runtime::note_frame_committed(&mut app, 200, true));
    assert_eq!(app.yolo_acknowledgment_commit_count, 1);
    assert!(app.permission_state.yolo_acknowledgment_attempted);
    assert!(app.permission_state.yolo_acknowledged);
    assert_eq!(app.permission_state.yolo_warning.visible_since_ms, Some(200));

    block_on(Runtime::note_frame_committed(&mut app, 300, true));
    assert_eq!(app.yolo_acknowledgment_commit_count, 1);
    app.footer_requested = false;
    Runtime::tick(&mut app, 4_199);
    assert!(Runtime::yolo_warning_active(&app));
    Runtime::tick(&mut app, 4_200);
    assert!(!Runtime::yolo_warning_active(&app));
    assert!(app.footer_requested);
}

#[test]
fn yolo_warning_counts_only_committed_visible_intervals() {
    let mut warning = YoloWarning::default();
    warning.arm();

    warning.frame_committed(100, true);
    warning.frame_committed(1_100, false);
    assert_eq!(warning.remaining_visible_ms, 3_000);
    assert!(!warning.tick(10_000));

    warning.frame_committed(12_000, true);
    assert!(!warning.tick(14_999));
    assert!(warning.tick(15_000));
}

#[test]
fn failed_yolo_acknowledgment_is_attempted_at_most_once_per_process() {
    let mut app = TestApp {
        yolo_acknowledgment_commit_succeeds: false,
        ..TestApp::default()
    };

    Runtime::set_mode(&mut app, PermissionMode::Yolo);
    block_on(Runtime::note_frame_committed(&mut app, 100, true));
    block_on(Runtime::note_frame_committed(&mut app, 200, true));

    assert_eq!(app.yolo_acknowledgment_commit_count, 1);
    assert!(!app.permission_state.yolo_acknowledged);
    assert!(Runtime::yolo_warning_active(&app));
}

#[test]
fn toggle_mode_cycles_ask_auto_yolo_and_persists() {
    let mut app = TestApp {
        permission_mode: PermissionMode::Ask,
        ..TestApp::default()
    };

    for expected in [PermissionMode::Auto, PermissionMode::Yolo, PermissionMode::Ask] {
        block_on(Runtime::toggle_mode(&mut app)).expect("mode toggle succeeds");
        assert_eq!(app.permission_mode, expected);
        assert_eq!(app.worker.synced_mode, Some(expected));
        assert!(app.footer_requested);
        app.footer_requested = false;
    }
    assert_eq!(app.worker.mode_sync_count, 3);
    assert_eq!(app.permission_mode_preference_commit_count, 3);
}

#[test]
fn set_mode_syncs_queued_prompts_without_persisting_or_rendering() {
    let mut app = TestApp::default();

    Runtime::set_mode(&mut app, PermissionMode::Auto);

    assert_eq!(app.permission_mode, PermissionMode::Auto);
    assert_eq!(app.worker.synced_mode, Some(PermissionMode::Auto));
    assert_eq!(app.worker.mode_sync_count, 1);
    assert_eq!(app.permission_mode_preference_commit_count, 0);
    assert!(!app.footer_requested);
}

#[test]
fn reset_clears_grants_before_syncing_permission_state() {
    let mut app = TestApp {
        permission_mode: PermissionMode::Auto,
        grant_count: 1,
        ..TestApp::default()
    };

    block_on(Runtime::reset(&mut app)).expect("reset succeeds");

    assert_eq!(app.permission_mode, PermissionMode::Ask);
    assert_eq!(app.grant_count, 0);
    assert_eq!(app.worker.synced_state_mode, Some(PermissionMode::Ask));
    assert_eq!(app.worker.synced_state_grant_count, 0);
    assert_eq!(app.worker.state_sync_count, 1);
    assert_eq!(app.permission_mode_preference_commit_count, 1);
    assert_eq!(app.last_preference_permission_mode, Some(PermissionMode::Ask));
    assert_eq!(app.worker.mode_sync_count, 0);
    assert!(app.footer_requested);

    let snapshot = app
        .permission_commit_snapshot
        .expect("reset persistence takes a snapshot");
    assert_eq!(snapshot.engine_mode, PermissionMode::Ask);
    assert_eq!(snapshot.engine_grant_count, 0);
    assert_eq!(snapshot.synced_mode, None);
    assert_eq!(snapshot.mode_sync_count, 0);
    assert_eq!(snapshot.synced_state_mode, Some(PermissionMode::Ask));
    assert_eq!(snapshot.synced_state_grant_count, 0);
    assert_eq!(snapshot.state_sync_count, 1);
}

struct FixedClock;

impl Clock for FixedClock {
    fn now(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH
    }

    fn elapsed(&self) -> Duration {
        Duration::from_millis(7_321)
    }
}

#[test]
fn monotonic_millis_uses_the_injected_host_clock() {
    assert_eq!(monotonic_millis(&FixedClock), 7_321);
}
