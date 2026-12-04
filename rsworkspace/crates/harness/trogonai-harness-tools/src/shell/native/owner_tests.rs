use super::TerminalOwnerSession;
use trogonai_harness_session::NativeWritableSession;

#[test]
fn a_mutex_with_nothing_open_resolves_to_nothing_to_own() {
    let owner: std::sync::Mutex<Option<NativeWritableSession>> = std::sync::Mutex::new(None);
    assert!(owner.resolve().is_none());
}
