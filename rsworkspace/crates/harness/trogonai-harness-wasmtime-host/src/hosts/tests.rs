//! Unit tests.

use super::*;
use crate::storage::test_session_record;
use crate::{HostPolicy, HostStores, InMemoryConfigBackend, InMemoryPolicy, UnavailableHistoryBackend};

#[derive(Debug)]
struct MalformedPolicy;

impl HostPolicy for MalformedPolicy {
    fn config_access(&self) -> Result<(), config_store::ConfigError> {
        Err(config_store::ConfigError::Unavailable)
    }

    fn session_access(&self) -> Result<(), session_store::SessionError> {
        Err(session_store::SessionError::InvalidRecord)
    }

    fn oauth_access(&self) -> Result<(), oauth_store::OauthStoreError> {
        Err(oauth_store::OauthStoreError::InvalidRecord)
    }

    fn history_access(&self) -> Result<(), prompt_history::HistoryError> {
        Err(prompt_history::HistoryError::WriteFailed)
    }

    fn clipboard_access(&self) -> Result<(), clipboard::ClipboardError> {
        Err(clipboard::ClipboardError::Denied)
    }

    fn workspace_info(&self) -> Result<Option<workspace::WorkspaceInfo>, workspace::WorkspaceError> {
        Err(workspace::WorkspaceError::Unavailable)
    }
}

#[test]
fn a_host_without_a_terminal_refuses_the_cursor_probe() {
    let state = HostState::denied();
    assert!(matches!(
        state.policy.cursor_position(),
        Err(terminal_host::TerminalError::Unavailable)
    ));
    assert!(matches!(
        state.policy.query_background(),
        Err(terminal_host::TerminalError::Unavailable)
    ));
}

#[tokio::test]
async fn denied_policy_blocks_backend_operations() {
    let mut state = HostState::with_policy(MalformedPolicy);

    assert!(matches!(
        set_config(
            Arc::clone(&state.policy),
            Arc::clone(&state.stores.config),
            state.store_scope.clone(),
            "config".into(),
            b"{}".to_vec(),
        )
        .await,
        Err(config_store::ConfigError::Unavailable)
    ));
    assert!(matches!(
        append_history(
            Arc::clone(&state.policy),
            Arc::clone(&state.stores.history),
            state.store_scope.clone(),
            0,
            "/workspace".into(),
            b"prompt".to_vec(),
        )
        .await,
        Err(prompt_history::HistoryError::WriteFailed)
    ));
    assert!(matches!(
        commit_session(
            Arc::clone(&state.policy),
            Arc::clone(&state.stores.sessions),
            state.store_scope.clone(),
            "session".into(),
            b"{}".to_vec(),
            None,
        )
        .await,
        Err(session_store::SessionError::InvalidRecord)
    ));
    assert!(matches!(
        commit_oauth(
            Arc::clone(&state.policy),
            Arc::clone(&state.stores.oauth),
            state.store_scope.clone(),
            "provider".into(),
            b"{}".to_vec(),
            None,
        )
        .await,
        Err(oauth_store::OauthStoreError::InvalidRecord)
    ));
    assert!(matches!(
        put_result(
            Arc::clone(&state.policy),
            Arc::clone(&state.stores.results),
            state.store_scope.clone(),
            tool_result("blocked"),
        )
        .await,
        Err(result_store::ResultStoreError::Unavailable)
    ));

    assert_eq!(
        state
            .stores
            .config
            .config_get(&state.store_scope, "mode".into())
            .await
            .unwrap(),
        None
    );
    assert!(
        state
            .stores
            .history
            .history_recent(&state.store_scope, "/workspace".into(), 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        state
            .stores
            .sessions
            .session_load(&state.store_scope, "session".into())
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        state
            .stores
            .oauth
            .oauth_load(&state.store_scope, "provider".into())
            .await
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        state
            .stores
            .results
            .result_read(&state.store_scope, "result-1".into(), 0, 1)
            .await,
        Err(result_store::ResultStoreError::NotFound)
    ));
    assert!(matches!(
        write_clipboard(&mut state, "secret".into()),
        Err(clipboard::ClipboardError::Denied)
    ));
    assert!(matches!(
        state.policy.list_tools(),
        Err(host_tools::ToolError::Unavailable)
    ));
    assert!(matches!(
        state.policy.call_tool(host_tools::ToolCall {
            session_id: "session".into(),
            turn_id: 1,
            id: "call".into(),
            name: "shell".into(),
            input_json: "{}".into(),
            workspace_ids: vec!["workspace-0".into()],
            input_byte_length: 2,
            max_result_bytes: 1024,
            deadline_after_nanos: None,
            cancelled: false,
            replay_policy: crate::core::trogonstack::trogonai_tool::types::HostReplayPolicy::Never,
            metadata: Vec::new(),
        }),
        Err(host_tools::ToolError::Denied)
    ));
    assert!(matches!(
        state.policy.workspace_info(),
        Err(workspace::WorkspaceError::Unavailable)
    ));
    assert!(matches!(
        state.policy.execute("pwd".into(), 1_000),
        Err(workspace::WorkspaceError::Denied)
    ));
}

#[tokio::test]
async fn injected_backend_does_not_share_authority_by_default() {
    let config = Arc::new(InMemoryConfigBackend::new());
    let first_stores = HostStores::in_memory().with_config(Arc::clone(&config) as _);
    let second_stores = HostStores::in_memory().with_config(config);
    let first = HostState::with_stores(InMemoryPolicy, first_stores);
    let second = HostState::with_stores(InMemoryPolicy, second_stores);

    set_config(
        Arc::clone(&first.policy),
        Arc::clone(&first.stores.config),
        first.store_scope.clone(),
        "mode".into(),
        b"ask".to_vec(),
    )
    .await
    .unwrap();

    assert_eq!(
        second
            .stores
            .config
            .config_get(&second.store_scope, "mode".into())
            .await
            .unwrap(),
        None
    );
}

#[tokio::test]
async fn host_selected_scope_shares_state_across_host_states() {
    let config = Arc::new(InMemoryConfigBackend::new());
    let first_stores = HostStores::in_memory().with_config(Arc::clone(&config) as _);
    let second_stores = HostStores::in_memory().with_config(config);
    let first = HostState::with_stores(InMemoryPolicy, first_stores);
    let second = HostState::with_stores(InMemoryPolicy, second_stores).with_store_scope(first.store_scope.clone());

    set_config(
        Arc::clone(&first.policy),
        Arc::clone(&first.stores.config),
        first.store_scope.clone(),
        "mode".into(),
        b"ask".to_vec(),
    )
    .await
    .unwrap();

    assert_eq!(
        second
            .stores
            .config
            .config_get(&second.store_scope, "mode".into())
            .await
            .unwrap(),
        Some(b"ask".to_vec())
    );
}

#[tokio::test]
async fn session_and_oauth_reject_stale_revisions() {
    let state = HostState::in_memory();

    let session_revision = commit_session(
        Arc::clone(&state.policy),
        Arc::clone(&state.stores.sessions),
        state.store_scope.clone(),
        "session".into(),
        test_session_record("session", 1),
        None,
    )
    .await
    .unwrap();
    assert!(matches!(
        commit_session(
            Arc::clone(&state.policy),
            Arc::clone(&state.stores.sessions),
            state.store_scope.clone(),
            "session".into(),
            test_session_record("session", 2),
            Some(vec![0; 32]),
        )
        .await,
        Err(session_store::SessionError::RevisionConflict)
    ));
    commit_session(
        Arc::clone(&state.policy),
        Arc::clone(&state.stores.sessions),
        state.store_scope.clone(),
        "session".into(),
        test_session_record("session", 2),
        Some(session_revision),
    )
    .await
    .unwrap();

    let oauth_revision = commit_oauth(
        Arc::clone(&state.policy),
        Arc::clone(&state.stores.oauth),
        state.store_scope.clone(),
        "provider".into(),
        b"one".to_vec(),
        None,
    )
    .await
    .unwrap();
    assert!(matches!(
        commit_oauth(
            Arc::clone(&state.policy),
            Arc::clone(&state.stores.oauth),
            state.store_scope.clone(),
            "provider".into(),
            b"two".to_vec(),
            Some(vec![0]),
        )
        .await,
        Err(oauth_store::OauthStoreError::RevisionConflict)
    ));
    commit_oauth(
        Arc::clone(&state.policy),
        Arc::clone(&state.stores.oauth),
        state.store_scope.clone(),
        "provider".into(),
        b"two".to_vec(),
        Some(oauth_revision),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn result_store_round_trips() {
    let allowed = HostState::in_memory();
    let spill = put_result(
        Arc::clone(&allowed.policy),
        Arc::clone(&allowed.stores.results),
        allowed.store_scope.clone(),
        tool_result("hello"),
    )
    .await
    .unwrap();
    assert_eq!(
        allowed
            .stores
            .results
            .result_read(&allowed.store_scope, spill.id, 0, 16)
            .await
            .unwrap(),
        b"hello"
    );
}

#[tokio::test]
async fn independent_slots_mix_sessions_with_unavailable_history() {
    let stores = HostStores::in_memory().with_history(Arc::new(UnavailableHistoryBackend));
    let state = HostState::with_stores(InMemoryPolicy, stores);

    commit_session(
        Arc::clone(&state.policy),
        Arc::clone(&state.stores.sessions),
        state.store_scope.clone(),
        "session".into(),
        test_session_record("session", 1),
        None,
    )
    .await
    .expect("session slot is still in-memory");
    commit_oauth(
        Arc::clone(&state.policy),
        Arc::clone(&state.stores.oauth),
        state.store_scope.clone(),
        "provider".into(),
        b"token".to_vec(),
        None,
    )
    .await
    .expect("oauth slot is still in-memory");
    assert!(matches!(
        append_history(
            Arc::clone(&state.policy),
            Arc::clone(&state.stores.history),
            state.store_scope.clone(),
            0,
            "/workspace".into(),
            b"prompt".to_vec(),
        )
        .await,
        Err(prompt_history::HistoryError::Unavailable)
    ));
    assert!(
        state
            .stores
            .sessions
            .session_load(&state.store_scope, "session".into())
            .await
            .unwrap()
            .is_some()
    );
}

fn tool_result(text: &str) -> host_tools::ToolResult {
    host_tools::ToolResult {
        call_id: "call".into(),
        is_error: false,
        content: vec![host_tools::RichContent::Text(text.into())],
        spill: None,
        touched_paths: Vec::new(),
        coverage: None,
        read: None,
        usage: None,
        metadata: Vec::new(),
    }
}
