use std::num::{NonZeroU32, NonZeroU64};
use std::path::PathBuf;
use std::rc::Rc;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_acp::resolved_credential::ResolvedCredential;
use trogonai_harness_agent::model_call_hook::{CallMessages, ModelCallIndex};
use trogonai_harness_host::MapEnvironment;
use trogonai_harness_host::model_call_plugin::{
    AfterCall, BeforeCall, CallDecision, ModelCallConnector, ModelCallPluginError,
};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_types::{Message, StepId};

use super::*;
use crate::entry::{
    AcpOptions, EntryConfigKind, EntryDeps, LaunchModifiers, Machine, NativeAcpStreams, ProfileSeams, RunResult,
    SystemEntropy,
};

fn deps(pairs: &[(&str, &str)]) -> Rc<EntryDeps> {
    let environment: MapEnvironment = pairs.iter().copied().collect();
    let machine = Machine::over(
        Arc::new(environment),
        std::env::current_dir().expect("a working directory"),
        SystemEntropy::open().expect("entropy opens"),
        Arc::new(NativeAcpStreams),
    );
    let home = MemoryPrivateDir::with_mode(trogonai_harness_host::Mode::PRIVATE_DIR);
    let profile = ProfileSeams::over(&machine, home, PathBuf::from("/home/ada"));
    Rc::new(EntryDeps::over(machine, profile))
}

struct Aborting;

#[async_trait(?Send)]
impl ModelCallConnector for Aborting {
    async fn before_call(&self, _input: BeforeCall) -> Result<CallDecision, ModelCallPluginError> {
        Ok(CallDecision::Abort)
    }

    async fn after_call(&self, _input: AfterCall) -> Result<Option<String>, ModelCallPluginError> {
        Ok(None)
    }
}

#[test]
fn nothing_is_selected_unless_the_launcher_names_a_component() {
    assert!(select(&MapEnvironment::default()).expect("unset is fine").is_none());
}

#[test]
fn an_invalid_selection_is_refused() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let missing = directory.path().join("missing.wasm").display().to_string();
    let folder = directory.path().display().to_string();
    for value in ["", "relative.wasm", missing.as_str(), folder.as_str()] {
        let environment: MapEnvironment = [(VARIABLE, value)].into_iter().collect();
        let error = select(&environment).expect_err("refused");
        assert!(error.starts_with(VARIABLE), "{error}");
    }
}

#[test]
fn the_acp_server_refuses_an_invalid_selection_before_it_serves() {
    let deps = deps(&[(VARIABLE, "relative.wasm")]);
    assert_eq!(
        deps.run_acp_server(AcpOptions::default(), LaunchModifiers::default()),
        RunResult::HandledFailure
    );
}

#[test]
fn only_the_acp_launch_config_carries_the_plugin() {
    let deps = deps(&[("TROGONAI_AGENT_BENCH", "1")]);
    let credential = ResolvedCredential::unresolved();
    let plain = deps.acp_launch_config(AcpOptions::default(), LaunchModifiers::default(), &credential, None);
    assert!(plain.model_call_hook.is_none());

    let plugin = ModelCallPlugin::new(Arc::new(Aborting));
    let launch = deps.acp_launch_config(
        AcpOptions::default(),
        LaunchModifiers::default(),
        &credential,
        Some(plugin),
    );
    let hook = launch.model_call_hook.expect("the plugin is installed");
    let call = ModelCallIndex {
        turn: NonZeroU64::MIN,
        step: StepId::new(1),
        call: NonZeroU64::MIN,
        attempt: NonZeroU32::MIN,
    };
    assert_eq!(
        block_on(hook.before_call(call, &[Message::user("hello")])),
        CallMessages::Abort
    );
    assert!(
        deps.launch_config(EntryConfigKind::Full, credential)
            .model_call_hook
            .is_none()
    );
}
