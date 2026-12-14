//! Unit tests for the `embedded` module.

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_acp::jsonrpc::{AsyncByteSource, FrameSink};
use trogonai_harness_agent::context_contract::{EmptyContextProvider, Registry as ContextRegistry};
use trogonai_harness_agent::launch_config::LaunchConfig;
use trogonai_harness_config::{MaxAgentSteps, PromptPolicy};
use trogonai_harness_contracts::provider::{EventStream, ProviderError, ProviderRequest, StreamProvider};
use trogonai_harness_gateway::DEFAULT_MODEL;
use trogonai_harness_host::MapEnvironment;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host_native::SystemEntropy;
use trogonai_harness_tooling::{ReadOnlyTools, builtin_mode_set};
use trogonai_harness_types::ModelId;

use super::super::constants::{GATEWAY_RETRY_COUNT, MODELS_PATH};
use super::super::{AcpStandardStreams, EntryDeps, Machine, ProfileSeams, ToolLimits};
use super::Transport;

struct NoStreams;

impl AcpStandardStreams for NoStreams {
    fn acp_reader(&self) -> Result<Box<dyn AsyncByteSource>, String> {
        Err("an embedded session reads no standard input".to_owned())
    }

    fn acp_writer(&self) -> Box<dyn FrameSink> {
        Box::new(super::NoPeer)
    }
}

struct Unreachable;

#[async_trait]
impl StreamProvider for Unreachable {
    async fn stream(&self, _: ProviderRequest) -> Result<EventStream, ProviderError> {
        Err(ProviderError::Malformed(
            "opening a session sends no request".to_owned(),
        ))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

fn deps() -> EntryDeps {
    let machine = Machine::over(
        Arc::new(MapEnvironment::default()),
        std::env::current_dir().expect("a working directory"),
        SystemEntropy::open().expect("entropy opens"),
        Arc::new(NoStreams),
    );
    let home = MemoryPrivateDir::with_mode(trogonai_harness_host::Mode::PRIVATE_DIR);
    let profile = ProfileSeams::over(&machine, home, PathBuf::from("/home/ada"));
    EntryDeps::over(machine, profile)
}

#[test]
fn an_embedded_launch_carries_the_production_gateway_and_the_canonical_workspace() {
    let deps = deps();
    let launch = deps.embedded_launch();

    assert_eq!(launch.default_model.as_str(), DEFAULT_MODEL);
    assert_eq!(launch.retry_count, GATEWAY_RETRY_COUNT);
    assert_eq!(launch.models_path, MODELS_PATH);
    assert_eq!(
        launch.workspace,
        std::fs::canonicalize(std::env::current_dir().expect("a working directory")).expect("the cwd resolves")
    );
}

#[test]
fn an_embedded_session_opens_in_the_profile_session_store_from_inside_an_executor() {
    let deps = deps();
    let launch = deps.embedded_launch();
    let limits = ToolLimits::FULL;
    let cfg: LaunchConfig<Transport> = LaunchConfig::new(
        launch.default_model,
        MaxAgentSteps::from_count(0),
        launch.retry_count,
        launch.chat_url,
        launch.models_path,
        launch.gateway,
        launch.secrets,
        PromptPolicy::new("embedded"),
        ContextRegistry::new(Arc::new(EmptyContextProvider)),
        builtin_mode_set(ReadOnlyTools::none()),
        limits.max_list_entries,
        limits.max_read_file_bytes,
        limits.max_read_file_lines,
        limits.max_read_file_line_len,
        limits.max_command_output_bytes,
        limits.max_tool_result_bytes,
        limits.max_history_turns,
    )
    .with_stream_provider(Arc::new(Unreachable))
    .with_workspace_root_override(launch.workspace);

    let opening = deps
        .open_embedded_session(cfg, launch.credential)
        .expect("the session store opens");
    let runtime = block_on(opening).expect("the session opens");

    let directory = runtime.directory().expect("a native session keeps its files on disk");
    assert!(
        directory.ends_with(runtime.id().as_str()),
        "the session directory {} is named for the session",
        directory.display()
    );
    runtime.close();
}
