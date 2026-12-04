use std::sync::Arc;

use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_session::child_store::{ManagedChildKind, Mode, SessionChildCapability};

use super::*;

fn named(name: &str) -> trogonai_harness_session::child_store::ManagedName {
    trogonai_harness_session::child_store::ManagedName::new(name).expect("a valid managed name")
}

#[test]
fn readable_background_branches_pass_the_check() {
    let root = MemoryPrivateDir::new();
    let mut capability = futures_executor::block_on(SessionChildCapability::init_legacy_background_routes(
        Arc::clone(&root) as Arc<dyn PrivateDirHandle>,
        "/home/p/.trogonai-agent/background",
        Mode::Writable,
    ))
    .expect("a directory trogonai may hold");

    futures_executor::block_on(capability.create_exclusive_file(ManagedChildKind::BackgroundRecords, &named("r.json")))
        .expect("a record trogonai may file");
    futures_executor::block_on(capability.create_exclusive_file(ManagedChildKind::BackgroundLogs, &named("p.log")))
        .expect("a log trogonai may file");

    assert!(futures_executor::block_on(
        BackgroundManagedRecordCheck.inspect_background_branches(&mut capability)
    ));
}

#[test]
fn an_empty_legacy_background_hold_still_passes_the_check() {
    let root = MemoryPrivateDir::new();
    let mut capability = futures_executor::block_on(SessionChildCapability::init_legacy_background_routes(
        Arc::clone(&root) as Arc<dyn PrivateDirHandle>,
        "/home/p/.trogonai-agent/background",
        Mode::ReadOnly,
    ))
    .expect("a directory trogonai may hold");

    assert!(futures_executor::block_on(
        BackgroundManagedRecordCheck.inspect_background_branches(&mut capability)
    ));
}
