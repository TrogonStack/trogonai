//! Running-component proof for native store slots, OAuth writes, and file tools.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use std::path::PathBuf;
use std::sync::Arc;

use support::{durable_session, native_session_store, required_component};
use trogonai_harness_host::memory::{FixedClock, FixedTimer, MemorySecretStore};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{CancelToken, Mode, PrivateStore};
use trogonai_harness_session::durable_state::DecodeLimits;
use trogonai_harness_session::durable_state_codec::decode_state;
use trogonai_harness_types::{Profile, UnixMillis};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::host_mutations;
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::host_tools::{RichContent, ToolCall, ToolError};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::prompt_history::HistoryError;
use trogonai_harness_wasmtime_host::{
    HostState, HostStores, LockedRevisionedSecretStore, NativeCapabilityOptions, NativeOauthBackend,
    NativeSessionBackend, StoreScope, UnavailableHistoryBackend, core, core_linker, engine, store, terminal_linker,
};
use wasmtime::Store;
use wasmtime::component::{Component, Resource};

async fn instantiate_core(path: PathBuf, state: HostState) -> anyhow::Result<Store<HostState>> {
    let engine = engine()?;
    let component = Component::from_file(&engine, path)?;
    let linker = core_linker(&engine)?;
    let mut store = store(&engine, state);
    let instance = core::Core::instantiate_async(&mut store, &component, &linker).await?;
    let lifecycle = instance.trogonstack_trogonai_core_lifecycle();
    let options = core::exports::trogonstack::trogonai::core_lifecycle::Initialization { configuration: None };
    store
        .run_concurrent(async |accessor| lifecycle.call_initialize(accessor, options).await)
        .await??
        .map_err(|error| anyhow::anyhow!("core initialize failed: {error:?}"))?;
    Ok(store)
}

async fn link_terminal(path: PathBuf, state: HostState) -> anyhow::Result<Store<HostState>> {
    let engine = engine()?;
    let component = Component::from_file(&engine, path)?;
    let linker = terminal_linker(&engine)?;
    let mut store = store(&engine, state);
    linker.instantiate_async(&mut store, &component).await?;
    Ok(store)
}

fn tool_call(id: &str, name: &str, input_json: &str) -> ToolCall {
    ToolCall {
        session_id: "session".to_owned(),
        turn_id: 1,
        id: id.to_owned(),
        name: name.to_owned(),
        input_json: input_json.to_owned(),
        workspace_ids: vec!["workspace-0".to_owned()],
        input_byte_length: u64::try_from(input_json.len()).expect("input length"),
        max_result_bytes: 1024 * 1024,
        deadline_after_nanos: None,
        cancelled: false,
        replay_policy: trogonai_harness_wasmtime_host::core::trogonstack::trogonai_tool::types::HostReplayPolicy::Never,
        metadata: Vec::new(),
    }
}

fn temp_workspace() -> PathBuf {
    let dir = support::temp_dir().join(format!(
        "trogonai-native-composition-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "TROGONAI_AGENT_SKIP_COMPONENT_TESTS=1 was set when this test binary was built: the \
              component artifact this test needs was not found. See required_component's \
              own message for what was verified. Rebuild without the variable set to run \
              this test for real."
)]
#[tokio::test]
async fn native_session_round_trips_through_a_running_core_and_terminal() -> anyhow::Result<()> {
    let (Some(core_path), Some(terminal_path)) = (
        required_component("trogonai-core.wasm"),
        required_component("trogonai-term.wasm"),
    ) else {
        return Ok(());
    };

    let native = native_session_store();
    let stores = HostStores::in_memory().with_sessions(Arc::new(NativeSessionBackend::new(native.clone())));
    let (id, first_bytes) = durable_session("shared-native", 200);
    native.commit_encoded(&first_bytes, None).await.expect("native write");

    let scope = StoreScope::isolated(native.session_store().workspace_root().clone());
    let core_state = HostState::with_in_memory_stores(stores.clone()).with_store_scope(scope.new_session());
    core_state.admit_session_root(id.clone())?;
    let core_store = instantiate_core(core_path, core_state).await?;
    let loaded = core_store
        .data()
        .session_load(id.as_str().to_owned())
        .await
        .expect("WIT load")
        .expect("stored session");
    let decoded = decode_state(
        std::str::from_utf8(&loaded.value).expect("utf-8"),
        DecodeLimits::default(),
    )
    .expect("native codec");
    assert_eq!(decoded.id, id);
    assert_eq!(decoded.updated_at, UnixMillis::new(200));

    let (_, second_bytes) = durable_session("shared-native", 300);
    core_store
        .data()
        .session_commit(id.as_str().to_owned(), second_bytes, Some(loaded.revision))
        .await
        .expect("WIT commit");

    let terminal_state = HostState::with_in_memory_stores(stores).with_store_scope(scope.new_session());
    terminal_state.admit_session_root(id.clone())?;
    let terminal_store = link_terminal(terminal_path, terminal_state).await?;
    let reloaded = terminal_store
        .data()
        .session_load(id.as_str().to_owned())
        .await
        .expect("terminal WIT load")
        .expect("updated session");
    let decoded = decode_state(
        std::str::from_utf8(&reloaded.value).expect("utf-8"),
        DecodeLimits::default(),
    )
    .expect("native codec after commit");
    assert_eq!(decoded.updated_at, UnixMillis::new(300));

    let native_reload = native
        .load_encoded(&id)
        .await
        .expect("native reread")
        .expect("still on native storage");
    assert_eq!(native_reload.value, reloaded.value);
    Ok(())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "TROGONAI_AGENT_SKIP_COMPONENT_TESTS=1 was set when this test binary was built: the \
              component artifact this test needs was not found. See required_component's \
              own message for what was verified. Rebuild without the variable set to run \
              this test for real."
)]
#[tokio::test]
async fn native_oauth_accepts_the_api_key_write_path() -> anyhow::Result<()> {
    let Some(core_path) = required_component("trogonai-core.wasm") else {
        return Ok(());
    };

    let profile = PrivateStore::new(MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR));
    let secrets = Arc::new(MemorySecretStore::new());
    let clock = FixedClock::new();
    let oauth = NativeOauthBackend::new(Arc::new(LockedRevisionedSecretStore::new(
        profile,
        secrets.clone(),
        Arc::new(clock.clone()),
        Arc::new(FixedTimer::on(clock)),
        CancelToken::new(),
    )));
    let stores = HostStores::in_memory().with_oauth(Arc::new(oauth));
    let store = instantiate_core(core_path, HostState::with_in_memory_stores(stores)).await?;

    store
        .data()
        .oauth_commit(Profile::API_KEY_FILE.to_owned(), b"from-guest".to_vec(), None)
        .await
        .expect("api-key write");
    let loaded = store
        .data()
        .oauth_load("gateway".to_owned())
        .await
        .expect("gateway read")
        .expect("shared native file");
    assert_eq!(loaded.value, b"from-guest");
    assert_eq!(secrets.get(Profile::API_KEY_FILE).as_deref(), Some("from-guest"));
    Ok(())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "TROGONAI_AGENT_SKIP_COMPONENT_TESTS=1 was set when this test binary was built: the \
              component artifact this test needs was not found. See required_component's \
              own message for what was verified. Rebuild without the variable set to run \
              this test for real."
)]
#[tokio::test]
async fn host_file_tools_are_served_by_components_beside_a_running_core() -> anyhow::Result<()> {
    let Some(core_path) = required_component("trogonai-core.wasm") else {
        return Ok(());
    };

    let root = temp_workspace();
    std::fs::write(root.join("note.txt"), "hello").unwrap();
    let capabilities = NativeCapabilityOptions::default().with_tool_roles(support::file_tool_roles(&root).await?);
    let mut store = instantiate_core(core_path, HostState::native(HostStores::in_memory(), capabilities)).await?;

    let tools = store.data().list_host_tools().expect("tools");
    for name in ["read_file", "write_file", "edit_file"] {
        assert_eq!(
            tools.iter().filter(|tool| tool.name == name).count(),
            1,
            "{name} is served once, by its component"
        );
    }

    let read = store
        .data()
        .call_host_tool(tool_call("c1", "read_file", r#"{"path":"note.txt"}"#))
        .await
        .expect("read");
    assert!(matches!(
        &read.content[0],
        RichContent::Text(text) if text == "<path>note.txt</path>\n<content>\n1: hello\n</content>"
    ));
    assert_eq!(
        read.call_id, "c1",
        "the host must answer under the id it was asked with; guests reject anything else"
    );

    let write = tool_call("c2", "write_file", r#"{"path":"nested/out.txt","content":"saved"}"#);
    assert!(matches!(
        store.data().call_host_tool(write.clone()).await,
        Err(ToolError::Denied)
    ));
    assert!(!root.join("nested").exists());
    let staged = store.data_mut().stage_host_mutation(write).await.expect("stage");
    let preview = host_mutations::HostStagedMutation::preview(store.data_mut(), Resource::new_borrow(staged.rep()))
        .expect("preview");
    assert_eq!(preview.after_bytes, 5);
    assert!(!root.join("nested").exists());
    host_mutations::HostStagedMutation::approve(
        store.data_mut(),
        Resource::new_borrow(staged.rep()),
        host_mutations::Approval::PersonOnce,
    )
    .expect("approve");
    // Staging and approval make no change; the write tool component makes it
    // when the guest commits, which the terminal and core journeys exercise.
    assert!(!root.join("nested").exists());
    host_mutations::HostStagedMutation::drop(store.data_mut(), staged)?;
    assert!(matches!(
        store
            .data()
            .call_host_tool(tool_call("c3", "read_file", r#"{"path":"../escape.txt"}"#))
            .await,
        Err(ToolError::Denied)
    ));
    Ok(())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "TROGONAI_AGENT_SKIP_COMPONENT_TESTS=1 was set when this test binary was built: the \
              component artifact this test needs was not found. See required_component's \
              own message for what was verified. Rebuild without the variable set to run \
              this test for real."
)]
#[tokio::test]
async fn running_core_mixes_replaced_default_and_unavailable_stores() -> anyhow::Result<()> {
    let Some(core_path) = required_component("trogonai-core.wasm") else {
        return Ok(());
    };

    let native = native_session_store();
    let stores = HostStores::in_memory()
        .with_sessions(Arc::new(NativeSessionBackend::new(native)))
        .with_history(Arc::new(UnavailableHistoryBackend));
    let store = instantiate_core(core_path, HostState::with_in_memory_stores(stores)).await?;

    let (id, bytes) = durable_session("mixed-native", 111);
    store
        .data()
        .session_commit(id.as_str().to_owned(), bytes, None)
        .await
        .expect("replaced session slot");
    store
        .data()
        .oauth_commit("gateway".to_owned(), b"token".to_vec(), None)
        .await
        .expect("default oauth slot");
    assert!(matches!(
        store
            .data()
            .history_append(0, "/workspace".to_owned(), b"prompt".to_vec())
            .await,
        Err(HistoryError::Unavailable)
    ));
    assert!(
        store
            .data()
            .session_load(id.as_str().to_owned())
            .await
            .expect("load")
            .is_some()
    );
    Ok(())
}
