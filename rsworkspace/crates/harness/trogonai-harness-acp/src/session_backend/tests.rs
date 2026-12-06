use futures_executor::block_on;

use super::*;

#[test]
fn the_null_backend_carries_no_session_method() {
    let mut state = crate::fixture::server_state();
    let msg = Message::default();
    let backend: &dyn SessionBackend<_> = &NoSessionBackend;

    assert_eq!(
        block_on(backend.new_session(&mut state, &msg)),
        Err(SessionBackendError::Unsupported)
    );
    assert_eq!(
        block_on(backend.remove_session(&mut state, &msg)),
        Err(SessionBackendError::Unsupported)
    );
    assert_eq!(backend.unsupported_message(), "Method not found");
    assert_eq!(backend.session_methods(), SessionMethods::NONE);
}

#[test]
fn the_null_backend_has_nowhere_to_write_a_model() {
    let host = crate::fixture::server_host();
    let session = crate::fixture::active_session();
    let backend: &dyn SessionBackend<trogonai_harness_host::memory::OfflineTransport> = &NoSessionBackend;
    let model = ModelId::new("gpt-5").expect("valid model id");

    let outcome = block_on(backend.commit_model(
        &session,
        &host,
        &model,
        crate::sessions::SessionSpeedSelection::current(&session.settings()),
    ));

    assert!(matches!(outcome, Err(ModelCommitError::PersistenceUnavailable)));
    assert_eq!(session.settings().model.as_str(), "gpt-4");
}

#[test]
fn only_an_indeterminate_commit_ends_the_connection() {
    assert!(ModelCommitError::Commit(CommitError::Indeterminate).terminates_connection());
    assert!(ModelCommitError::Commit(CommitError::CompactionIndeterminate).terminates_connection());
    assert!(!ModelCommitError::Commit(CommitError::Degraded).terminates_connection());
    assert!(!ModelCommitError::InvalidModel.terminates_connection());
    assert!(!ModelCommitError::PersistenceUnavailable.terminates_connection());
}
