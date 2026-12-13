//! The embedding surface a release is allowed to advertise.
//!
//! Every claim in `docs/reference/release.md` about embedding is asked of the
//! public API here: default-deny, five store slots that move independently of
//! each other, optional capabilities that stay denied until something grants them, and a
//! component lifecycle that ends without leaving a store handle behind.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use std::sync::Arc;

use support::{durable_session, required_component};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::clipboard::ClipboardError;
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::config_store::ConfigError;
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::host_tools::{
    RichContent, ToolCall, ToolError, ToolResult,
};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::prompt_history::HistoryError;
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::result_store::ResultStoreError;
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::session_store::SessionError;
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::url_opener::OpenOutcome;
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::workspace::WorkspaceError;
use trogonai_harness_wasmtime_host::oauth_storage::trogonstack::trogonai::oauth_store::OauthStoreError;
use trogonai_harness_wasmtime_host::{
    HostState, HostStores, InMemoryConfigBackend, InMemoryHistoryBackend, InMemoryOauthBackend, InMemoryResultBackend,
    InMemorySessionBackend, SessionBackend, UnavailableConfigBackend, UnavailableHistoryBackend,
    UnavailableOauthBackend, UnavailableResultBackend, UnavailableSessionBackend, core, core_linker, engine, store,
};
use wasmtime::component::Component;

fn tool_result(text: &str) -> ToolResult {
    ToolResult {
        call_id: "call".to_owned(),
        is_error: false,
        content: vec![RichContent::Text(text.to_owned())],
        spill: None,
        touched_paths: Vec::new(),
        coverage: None,
        read: None,
        usage: None,
        metadata: Vec::new(),
    }
}

fn tool_call(name: &str) -> ToolCall {
    ToolCall {
        session_id: "session".to_owned(),
        turn_id: 1,
        id: "call".to_owned(),
        name: name.to_owned(),
        input_json: "{}".to_owned(),
        workspace_ids: vec!["workspace-0".to_owned()],
        input_byte_length: 2,
        max_result_bytes: 1024 * 1024,
        deadline_after_nanos: None,
        cancelled: false,
        replay_policy: trogonai_harness_wasmtime_host::core::trogonstack::trogonai_tool::types::HostReplayPolicy::Never,
        metadata: Vec::new(),
    }
}

#[tokio::test]
async fn an_embedding_that_granted_nothing_refuses_every_store() {
    let state = HostState::denied();

    assert!(matches!(
        state.session_load("session".to_owned()).await,
        Err(SessionError::Unavailable)
    ));
    assert!(matches!(
        state
            .session_commit("session".to_owned(), durable_session("session", 1).1, None)
            .await,
        Err(SessionError::Unavailable)
    ));
    assert!(matches!(
        state.oauth_load("gateway".to_owned()).await,
        Err(OauthStoreError::Unavailable)
    ));
    assert!(matches!(
        state.oauth_commit("gateway".to_owned(), b"token".to_vec(), None).await,
        Err(OauthStoreError::Unavailable)
    ));
    assert!(matches!(
        state.config_get("mode".to_owned()).await,
        Err(ConfigError::Unavailable)
    ));
    assert!(matches!(
        state.config_set("mode".to_owned(), b"ask".to_vec()).await,
        Err(ConfigError::Unavailable)
    ));
    assert!(matches!(
        state
            .history_append(0, "/workspace".to_owned(), b"prompt".to_vec())
            .await,
        Err(HistoryError::Unavailable)
    ));
    assert!(matches!(
        state.result_put(tool_result("spilled")).await,
        Err(ResultStoreError::Unavailable)
    ));
}

#[tokio::test]
async fn an_embedding_that_granted_nothing_refuses_every_optional_capability() {
    let mut state = HostState::denied();

    assert_eq!(state.clipboard_write("secret".to_owned()), Err(ClipboardError::Denied));
    assert_eq!(state.open_url("https://example.com".to_owned()), OpenOutcome::Denied);
    assert!(matches!(
        state.workspace_execute("pwd".to_owned(), 1_000),
        Err(WorkspaceError::Denied)
    ));
    assert!(matches!(state.list_host_tools(), Err(ToolError::Unavailable)));
    assert!(matches!(
        futures_executor::block_on(state.call_host_tool(tool_call("read_file"))),
        Err(ToolError::Denied)
    ));
}

#[tokio::test]
async fn one_unavailable_slot_leaves_the_other_four_working() {
    let state = HostState::with_in_memory_stores(HostStores::in_memory().with_oauth(Arc::new(UnavailableOauthBackend)));

    assert!(matches!(
        state.oauth_commit("gateway".to_owned(), b"token".to_vec(), None).await,
        Err(OauthStoreError::Unavailable)
    ));
    state
        .session_commit("session".to_owned(), durable_session("session", 1).1, None)
        .await
        .expect("the session slot did not move");
    state
        .config_set("mode".to_owned(), b"ask".to_vec())
        .await
        .expect("the config slot did not move");
    state
        .history_append(0, "/workspace".to_owned(), b"prompt".to_vec())
        .await
        .expect("the history slot did not move");
    state
        .result_put(tool_result("kept"))
        .await
        .expect("the result slot did not move");
}

#[tokio::test]
async fn each_of_the_five_slots_is_the_only_one_its_choice_changes() {
    let all_unavailable = HostStores {
        sessions: Arc::new(UnavailableSessionBackend),
        oauth: Arc::new(UnavailableOauthBackend),
        config: Arc::new(UnavailableConfigBackend),
        history: Arc::new(UnavailableHistoryBackend),
        results: Arc::new(UnavailableResultBackend),
    };

    let sessions_only = HostState::with_in_memory_stores(HostStores {
        sessions: Arc::new(InMemorySessionBackend::new()),
        ..all_unavailable.clone()
    });
    sessions_only
        .session_commit("session".to_owned(), durable_session("session", 1).1, None)
        .await
        .expect("the one slot that was filled");
    assert!(matches!(
        sessions_only.oauth_load("gateway".to_owned()).await,
        Err(OauthStoreError::Unavailable)
    ));

    let oauth_only = HostState::with_in_memory_stores(HostStores {
        oauth: Arc::new(InMemoryOauthBackend::new()),
        ..all_unavailable.clone()
    });
    oauth_only
        .oauth_commit("gateway".to_owned(), b"token".to_vec(), None)
        .await
        .expect("the one slot that was filled");
    assert!(matches!(
        oauth_only.session_load("session".to_owned()).await,
        Err(SessionError::Unavailable)
    ));

    let config_only = HostState::with_in_memory_stores(HostStores {
        config: Arc::new(InMemoryConfigBackend::new()),
        ..all_unavailable.clone()
    });
    config_only
        .config_set("mode".to_owned(), b"ask".to_vec())
        .await
        .expect("the one slot that was filled");
    assert!(matches!(
        config_only
            .history_append(0, "/workspace".to_owned(), b"prompt".to_vec())
            .await,
        Err(HistoryError::Unavailable)
    ));

    let history_only = HostState::with_in_memory_stores(HostStores {
        history: Arc::new(InMemoryHistoryBackend::new()),
        ..all_unavailable.clone()
    });
    history_only
        .history_append(0, "/workspace".to_owned(), b"prompt".to_vec())
        .await
        .expect("the one slot that was filled");
    assert!(matches!(
        history_only.config_get("mode".to_owned()).await,
        Err(ConfigError::Unavailable)
    ));

    let results_only = HostState::with_in_memory_stores(HostStores {
        results: Arc::new(InMemoryResultBackend::new()),
        ..all_unavailable
    });
    let spill = results_only
        .result_put(tool_result("kept"))
        .await
        .expect("the one slot that was filled");
    assert_eq!(
        results_only.result_read(spill.id, 0, 16).await.expect("what was put"),
        b"kept"
    );
    assert!(matches!(
        results_only.session_load("session".to_owned()).await,
        Err(SessionError::Unavailable)
    ));
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "TROGONAI_AGENT_SKIP_COMPONENT_TESTS=1 was set when this test binary was built: the \
              component artifact this test needs was not found. See required_component's \
              own message for what was verified. Rebuild without the variable set to run \
              this test for real."
)]
#[tokio::test]
async fn a_core_component_that_shut_down_leaves_no_handle_on_the_store_it_was_given() -> anyhow::Result<()> {
    let Some(path) = required_component("trogonai-core.wasm") else {
        return Ok(());
    };

    let sessions = Arc::new(InMemorySessionBackend::new());
    let stores = HostStores::in_memory().with_sessions(Arc::clone(&sessions) as Arc<dyn SessionBackend>);
    assert_eq!(Arc::strong_count(&sessions), 2, "the test and the host");

    let engine = engine()?;
    let component = Component::from_file(&engine, path)?;
    let linker = core_linker(&engine)?;
    let mut store = store(&engine, HostState::with_in_memory_stores(stores));
    let instance = core::Core::instantiate_async(&mut store, &component, &linker).await?;
    let lifecycle = instance.trogonstack_trogonai_core_lifecycle();
    let options = core::exports::trogonstack::trogonai::core_lifecycle::Initialization { configuration: None };
    store
        .run_concurrent(async |accessor| lifecycle.call_initialize(accessor, options).await)
        .await??
        .map_err(|error| anyhow::anyhow!("core initialize failed: {error:?}"))?;
    store
        .run_concurrent(async |accessor| lifecycle.call_run(accessor).await)
        .await??
        .map_err(|error| anyhow::anyhow!("core run failed: {error:?}"))?;
    store
        .run_concurrent(async |accessor| lifecycle.call_shutdown(accessor).await)
        .await??
        .map_err(|error| anyhow::anyhow!("core shutdown failed: {error:?}"))?;

    // `instance` is a plain handle into the store, so the store is the thing
    // whose drop has to release the component's hold on the session store.
    drop(store);
    assert_eq!(
        Arc::strong_count(&sessions),
        1,
        "the shut-down component still holds a session store handle"
    );
    Ok(())
}
