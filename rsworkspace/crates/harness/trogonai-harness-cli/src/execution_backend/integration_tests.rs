//! Unit tests for the `execution_backend` module.

use super::*;
use crate::ask::run::{LoadStartupStateFn, ProcessQueuedPromptFn};
use std::sync::Mutex;
use trogonai_harness_host::{Clock, FileSystem, HttpTransport};

#[test]
#[ignore = "requires Docker and TROGONAI_AGENT_DOCKER_TEST_IMAGE with /bin/bash"]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "the ignored Docker test takes its image from the operator's process environment, which is how the test runner passes it"
    )
)]
fn real_headless_dispatch_uses_selected_docker_and_exposes_no_native_tool_routes() {
    let root = std::env::temp_dir().join(format!("trogonai-cli-docker-{}", std::process::id()));
    std::fs::create_dir(&root).expect("workspace");
    let root = root.canonicalize().expect("canonical workspace");
    let environment: Arc<dyn Environment> = Arc::new(
        trogonai_harness_host::MapEnvironment::new()
            .with(BACKEND_VARIABLE, "docker")
            .with(
                "TROGONAI_AGENT_DOCKER_IMAGE",
                std::env::var("TROGONAI_AGENT_DOCKER_TEST_IMAGE").expect("test image"),
            ),
    );
    let entropy = trogonai_harness_host_native::SystemEntropy::open().expect("entropy");
    let composition = compose(environment.as_ref(), &root, &entropy).expect("compose");
    let process: ProcessQueuedPromptFn<trogonai_harness_host::memory::OfflineTransport> =
        std::rc::Rc::new(move |ctx, _, _, _, _| {
            Box::pin(async move {
                assert_eq!(
                    ctx.deps
                        .tool_registry
                        .names()
                        .map(|name| name.as_str())
                        .collect::<Vec<_>>(),
                    vec!["shell", "shell_session"]
                );
                let command = "printf cli-proof > proof; printf docker-cli";
                let target = if cfg!(target_os = "macos") {
                    trogonai_harness_permissions::command_effect::TargetOs::MacOs
                } else {
                    trogonai_harness_permissions::command_effect::TargetOs::Linux
                };
                let shell_environment = trogonai_harness_tools::shell::command_environment(
                    trogonai_harness_contracts::CapturedCommandHost::Native,
                    Some(Path::new("/bin/bash")),
                    None,
                    target,
                )
                .expect("shell environment");
                let command_context = trogonai_harness_tooling::command_admission::CommandContext::new(
                    command,
                    ctx.workspace_root.display().to_string(),
                    false,
                    target,
                )
                .with_environment(shell_environment);
                let authority = trogonai_harness_tooling::command_admission::CommandExecutionAuthority::ShellAllowed {
                    fingerprint: trogonai_harness_tooling::command_admission::AdmissionFingerprint::new(
                        &command_context,
                    ),
                    source: trogonai_harness_tooling::command_admission::ShellAuthorizationSource::Yolo,
                };
                let grants = trogonai_harness_permissions::grant::SessionGrants::new();
                let advertised = Vec::new();
                let call = trogonai_harness_types::ToolCall::local(
                    trogonai_harness_types::ToolCallId::new("docker-dispatch").expect("call id"),
                    trogonai_harness_types::ToolName::new("shell").expect("tool"),
                    serde_json::json!({"action":"run", "command":command, "yield_time_ms":10000}).to_string(),
                );
                let request = trogonai_harness_agent::tool_contracts::ToolExecutionRequest::new(
                    call,
                    trogonai_harness_tooling::command_admission::ToolExecutionAuthority::RunCommand(authority),
                    &grants,
                    &advertised,
                    4096,
                );
                let outcome = trogonai_harness_agent::runtime_deps::ToolExecutor::execute(ctx, request)
                    .await
                    .expect("tool result");
                assert_eq!(
                    outcome.status,
                    trogonai_harness_agent::tool_contracts::ToolExecutionStatus::Success,
                    "{:?}",
                    outcome.model_output
                );
                assert!(outcome.model_output.contains("docker-cli"), "{}", outcome.model_output);
                Ok(())
            })
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
    let clock: Arc<dyn Clock> = Arc::new(trogonai_harness_host_native::SystemClock::new());
    let files: Arc<dyn FileSystem> = Arc::new(trogonai_harness_host_native::NativeFileSystem::new());
    let http: Arc<dyn HttpTransport> = Arc::new(trogonai_harness_host::memory::OfflineTransport);
    deps.clock = clock.clone();
    deps.timer = Arc::new(trogonai_harness_host_native::BlockingTimer);
    deps.files = files.clone();
    deps.host = trogonai_harness_host::Host::builder(
        trogonai_harness_host::Capabilities::current(),
        clock,
        files,
        http,
        Arc::new(trogonai_harness_host::NoSecretStore),
        Arc::new(trogonai_harness_host::NoUrlOpener),
    )
    .with_process(composition.process)
    .build();
    deps.pipeline_spawn = Some(composition.pipeline);
    deps.environment = environment;
    let original = deps.load_startup_state.clone();
    let startup_root = root.clone();
    let startup: LoadStartupStateFn = std::rc::Rc::new(move |model, steps, run| {
        let mut startup = original(model, steps, run)?;
        startup.workspace_root =
            trogonai_harness_workspace::root::WorkspaceRoot::new(startup_root.clone()).expect("root");
        startup.yolo_acknowledged = true;
        Ok(startup)
    });
    deps.load_startup_state = startup.clone();
    deps.load_startup_state_with_auth_mode = startup;
    let stdout = Arc::new(Mutex::new(String::new()));
    let captured = stdout.clone();
    deps.write_stdout = Arc::new(move |text| {
        captured.lock().expect("output").push_str(text);
        Ok(())
    });
    let config = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config.credential_resolver();
    let code = crate::ask::run::run_with_deps(
        &[
            "--json".into(),
            "--yolo".into(),
            "--no-save".into(),
            "verify Docker".into(),
        ],
        config.config(&resolver),
        deps,
    )
    .expect("headless run");
    assert_eq!(code, 0);
    assert_eq!(
        std::fs::read(root.join("proof")).expect("container wrote workspace proof"),
        b"cli-proof"
    );
    let document: serde_json::Value = serde_json::from_str(&stdout.lock().expect("output")).expect("JSON output");
    assert_eq!(document["tool_calls"][0]["name"], "shell");
    assert_eq!(document["tool_calls"][0]["status"], "success");
    std::fs::remove_dir_all(root).expect("remove workspace");
}
