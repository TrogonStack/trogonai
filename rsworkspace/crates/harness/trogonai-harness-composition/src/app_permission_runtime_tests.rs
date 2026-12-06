use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_config::{OpenMode, PrimaryLoad, StoreHost};
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, FixedTimer};
use trogonai_harness_host::private_state::Mode;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_interaction::app_permission_runtime::Runtime;

use super::*;

#[derive(Default)]
struct App {
    state: State,
    mode: PermissionMode,
    grants: usize,
    snapshots: Vec<PermissionSnapshot>,
    state_snapshots: Vec<PermissionSnapshot>,
    accepted: Vec<PermissionMode>,
    notices: Vec<SemanticNotice>,
    refuse_notice: bool,
    footer_requested: bool,
}

impl PermissionApplication for App {
    type Error = &'static str;

    fn permission_state(&self) -> &State {
        &self.state
    }

    fn permission_state_mut(&mut self) -> &mut State {
        &mut self.state
    }

    fn permission_mode(&self) -> PermissionMode {
        self.mode
    }

    fn set_permission_mode(&mut self, mode: PermissionMode) {
        self.mode = mode;
    }

    fn clear_permission_grants(&mut self) {
        self.grants = 0;
    }

    fn sync_queued_prompt_permission_snapshot(&mut self, snapshot: PermissionSnapshot) {
        self.snapshots.push(snapshot);
    }

    fn sync_queued_prompt_permission_state(&mut self, snapshot: PermissionSnapshot) -> Result<(), Self::Error> {
        self.state_snapshots.push(snapshot);
        Ok(())
    }

    fn persist_accepted_permission_mode(&mut self, mode: PermissionMode) -> Result<(), Self::Error> {
        self.accepted.push(mode);
        Ok(())
    }

    fn write_permission_notice(&mut self, notice: SemanticNotice) -> Result<(), Self::Error> {
        if self.refuse_notice {
            return Err("notice refused");
        }
        self.notices.push(notice);
        Ok(())
    }

    fn request_footer_render(&mut self) {
        self.footer_requested = true;
    }
}

fn store_host() -> StoreHost {
    let clock = FixedClock::new();
    StoreHost::new(
        Arc::new(clock.clone()),
        Arc::new(FixedTimer::on(clock)),
        Arc::new(FixedEntropy::zeroed()),
    )
}

fn writable_store() -> Store {
    let home = MemoryPrivateDir::new();
    home.put_file("settings.json", b"{}".to_vec(), Mode::PRIVATE_FILE);
    block_on(Store::open(
        home,
        "/home/ada/.trogonai-agent",
        OpenMode::Writable,
        store_host(),
    ))
    .expect("a writable private settings store")
}

#[test]
fn selecting_a_mode_updates_authority_before_both_persistence_surfaces() {
    let mut app = App::default();
    let mut store = writable_store();

    {
        let mut bindings = Bindings::new(&mut app, &mut store, Tracer::disabled());
        block_on(Runtime::select_mode(&mut bindings, PermissionMode::Yolo)).expect("selection succeeds");
    }

    assert_eq!(app.mode, PermissionMode::Yolo);
    assert_eq!(app.snapshots[0].mode, PermissionMode::Yolo);
    assert_eq!(app.accepted, [PermissionMode::Yolo]);
    assert!(app.footer_requested);
    let PrimaryLoad::Valid(bytes) = block_on(store.load_primary()).expect("settings remain readable") else {
        panic!("selection must leave a settings document");
    };
    assert!(
        String::from_utf8(bytes)
            .unwrap()
            .contains("\"permission_mode\":\"full-access\"")
    );
}

#[test]
fn a_failed_mode_write_keeps_the_runtime_change_and_reports_it() {
    let mut app = App::default();
    let mut store = Store::read_only_absent("/home/ada/.trogonai-agent", store_host());

    {
        let mut bindings = Bindings::new(&mut app, &mut store, Tracer::disabled());
        block_on(Runtime::select_mode(&mut bindings, PermissionMode::Auto))
            .expect("a reported settings failure is contained");
    }

    assert_eq!(app.mode, PermissionMode::Auto);
    assert!(app.footer_requested);
    assert_eq!(app.notices.len(), 1);
    assert_eq!(app.notices[0].topic, "permission-mode");
    assert!(app.notices[0].body.starts_with("active for this process but "));
}

#[test]
fn a_failed_yolo_acknowledgment_is_reported_and_attempted_only_once() {
    let mut app = App::default();
    let mut store = Store::read_only_absent("/home/ada/.trogonai-agent", store_host());

    {
        let mut bindings = Bindings::new(&mut app, &mut store, Tracer::disabled());
        Runtime::set_mode(&mut bindings, PermissionMode::Yolo);
        block_on(Runtime::note_frame_committed(&mut bindings, 100, true));
        block_on(Runtime::note_frame_committed(&mut bindings, 200, true));
    }

    assert!(app.state.yolo_acknowledgment_attempted);
    assert!(!app.state.yolo_acknowledged);
    assert_eq!(app.notices.len(), 1);
    assert_eq!(app.notices[0].topic, "yolo-acknowledgment");
}

#[test]
fn mode_persistence_propagates_a_notice_failure_before_footer_render() {
    let mut app = App {
        refuse_notice: true,
        ..App::default()
    };
    let mut store = Store::read_only_absent("/home/ada/.trogonai-agent", store_host());

    let error = {
        let mut bindings = Bindings::new(&mut app, &mut store, Tracer::disabled());
        block_on(Runtime::select_mode(&mut bindings, PermissionMode::Ask))
    };

    assert_eq!(error, Err("notice refused"));
    assert!(!app.footer_requested);
}
