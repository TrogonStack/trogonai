//! Tests for the shutdown report.

use super::*;
use futures_executor::block_on;
use trogonai_harness_host::Mode;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;

fn diagnostics(home: &MemoryPrivateDir) -> std::sync::Arc<MemoryPrivateDir> {
    home.put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR)
        .put_dir(Profile::DIAGNOSTICS_DIR, Mode::PRIVATE_DIR)
}

#[test]
fn a_recorded_report_is_private_and_read_back_by_the_next_run() {
    let home = MemoryPrivateDir::new();
    let store = ShutdownReportStore::new(PrivateStore::new(home.clone()));

    block_on(store.record("{\"total_ms\":7}")).expect("the report is recorded");

    let diagnostics = home
        .dir(Profile::DIR_NAME)
        .and_then(|profile| profile.dir(Profile::DIAGNOSTICS_DIR))
        .expect("the diagnostics directory is made");
    assert_eq!(
        diagnostics.mode_of(Profile::LAST_SHUTDOWN_FILE),
        Some(Mode::PRIVATE_FILE)
    );
    assert_eq!(
        block_on(store.previous()).map(|report| report.as_str().to_owned()),
        Some("{\"total_ms\":7}".to_owned())
    );
}

#[test]
fn a_profile_with_no_report_yields_none_and_gains_nothing() {
    let home = MemoryPrivateDir::new();
    let store = ShutdownReportStore::new(PrivateStore::new(home.clone()));

    assert_eq!(block_on(store.previous()), None);
    assert!(home.names().is_empty());
}

#[test]
fn a_report_past_the_bound_is_not_read() {
    let home = MemoryPrivateDir::new();
    diagnostics(&home).put_file(
        Profile::LAST_SHUTDOWN_FILE,
        vec![b' '; LAST_SHUTDOWN_REPORT_MAX_BYTES + 1],
        Mode::PRIVATE_FILE,
    );

    assert_eq!(
        block_on(ShutdownReportStore::new(PrivateStore::new(home)).previous()),
        None
    );
}

#[test]
fn a_report_name_held_by_a_link_is_neither_read_nor_written_through() {
    let home = MemoryPrivateDir::new();
    let diagnostics = diagnostics(&home);
    diagnostics.put_symlink_to(Profile::LAST_SHUTDOWN_FILE, "{\"total_ms\":1}", Mode::PRIVATE_FILE);
    let store = ShutdownReportStore::new(PrivateStore::new(home));

    assert_eq!(block_on(store.previous()), None);

    assert!(matches!(
        block_on(store.record("{\"total_ms\":2}")),
        Err(DurableError::PathUnsafe)
    ));
    assert_eq!(
        diagnostics.read_through_link(Profile::LAST_SHUTDOWN_FILE),
        Some(b"{\"total_ms\":1}".to_vec()),
        "what the link reaches is left as it was"
    );
}
