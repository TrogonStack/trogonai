use futures_executor::block_on;
use trogonai_harness_tools::shell::TerminalOwnerSession;

#[test]
fn a_fresh_session_runtime_holds_no_history() {
    let session = crate::fixture::active_session();

    assert!(session.runtime.borrow().history().is_empty());
}

#[test]
fn a_session_without_a_log_locks_to_nothing() {
    let session = crate::fixture::active_session();

    let log = block_on(session.log.lock());

    assert!(log.is_none());
    assert!(session.store.is_none());
    assert!(session.wasm.borrow().is_none());
}

#[test]
#[cfg(all(unix, not(target_arch = "wasm32")))]
fn an_absent_log_owns_no_terminal() {
    let session = crate::fixture::active_session();

    assert!(session.log.resolve().is_none());
}

#[test]
fn a_clone_shares_the_settings_with_the_original() {
    let session = crate::fixture::active_session();
    let handle = session.clone();

    handle.settings_mut().fast_mode = true;

    assert!(session.settings().fast_mode);
}
