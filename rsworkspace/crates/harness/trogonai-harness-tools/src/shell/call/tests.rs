use std::sync::Arc;

use futures_executor::block_on;
use std::sync::Mutex;
use trogonai_harness_contracts::{CapturedCommandHost, PermissionMode, ToolContext};
use trogonai_harness_host::memory::{FixedClock, FixedTimer, ScriptedPipeline};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_host::{ExitStatus, PipelineEvent, PipelineStream};
use trogonai_harness_permissions::command_effect::TargetOs;

use async_trait::async_trait;
use trogonai_harness_tooling::command_admission::{
    AdmissionFingerprint, CommandContext, CommandExecutionAuthority, ShellAuthorizationSource,
};
use trogonai_harness_tooling::command_artifact::{ArtifactError, ArtifactFiles, CommandArtifact, CommandArtifacts};
use trogonai_harness_tooling::command_output::Stream;
use trogonai_harness_tooling::managed_execution::Runtime;
use trogonai_harness_types::{SessionId, ToolCallId};

use super::*;
use crate::shell::input::{Action, Input};

fn context() -> ToolContext {
    ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(MemoryFileSystem::new().with_directory("/tmp")),
        session_id: SessionId::new("s1").expect("static session id"),
        call_id: ToolCallId::new("c1").expect("static call id"),
        mode: PermissionMode::Yolo,
        workspace_roots: vec![std::path::PathBuf::from("/tmp")],
        home: None,
        tool_result_store: None,
    }
}

fn shell_authority(
    command: &str,
    environment: trogonai_harness_contracts::CommandEnvironment,
) -> CommandExecutionAuthority {
    let command_context = CommandContext::new(command, "/tmp", false, TargetOs::Linux).with_environment(environment);
    CommandExecutionAuthority::ShellAllowed {
        fingerprint: AdmissionFingerprint::new(&command_context),
        source: ShellAuthorizationSource::Yolo,
    }
}

fn runtime() -> Arc<Runtime> {
    let spawn = Arc::new(ScriptedPipeline::answering(vec![
        PipelineEvent::Wrote {
            stage: 0,
            stream: PipelineStream::Stdout,
            bytes: b"done".to_vec(),
        },
        PipelineEvent::Ended {
            completeness: trogonai_harness_host::OutputCompleteness::Complete,
            status: ExitStatus::Code(0),
        },
    ]));
    let clock = FixedClock::new();
    Arc::new(Runtime::init(
        Some(spawn as Arc<dyn trogonai_harness_host::PipelineSpawn>),
        Arc::new(clock.clone()),
        Arc::new(FixedTimer::on(clock)),
        TargetOs::Linux,
    ))
}

fn exec(input: Input, runtime: Arc<Runtime>) -> ShellCallResult {
    let tool = context();
    let environment = command_environment(
        CapturedCommandHost::Native,
        Some(std::path::Path::new("/bin/bash")),
        None,
        TargetOs::Linux,
    )
    .expect("test environment");
    block_on(call(
        input,
        ShellExecutionContext {
            tool: &tool,
            runtime,
            authority: Some(shell_authority("sleep 2; printf done", environment)),
            captured_command_host: CapturedCommandHost::Native,
            login_shell: Some(std::path::Path::new("/bin/bash")),
            target_os: TargetOs::Linux,
            max_command_output_bytes: 4096,
            max_tool_result_bytes: 16 * 1024,
            command_timeout_ms: Some(2_000),
            command_artifacts: None,
            replay_capability: None,
            cancel_flag: None,
            publish_command_result: true,
            publish_tool_result_memory: true,
            result_commit_sink: None,
        },
        None,
    ))
    .expect("the shell call runs")
}

#[test]
fn a_captured_run_and_wait_publish_command_metadata() {
    let runtime = runtime();
    let started = exec(
        Input {
            action: Action::Run,
            command: Some("sleep 2; printf done".to_owned()),
            cwd: Some("/tmp".to_owned()),
            profile: None,
            shell: None,
            tty: false,
            yield_time_ms: 0,
            timeout_ms: None,
            reload: false,
            session_id: None,
            chars: None,
            force: false,
        },
        Arc::clone(&runtime),
    );
    assert!(started.body.contains("\"state\":\"running\""));
    let session_id = serde_json::from_str::<serde_json::Value>(&started.body)
        .expect("json")
        .get("session_id")
        .and_then(serde_json::Value::as_str)
        .expect("session id")
        .to_owned();
    let waited = exec(
        Input {
            action: Action::Interact,
            command: None,
            cwd: None,
            profile: None,
            shell: None,
            tty: false,
            yield_time_ms: 1_000,
            timeout_ms: None,
            reload: false,
            session_id: Some(session_id),
            chars: None,
            force: false,
        },
        runtime,
    );
    assert!(waited.body.contains("\"state\":\"completed\""));
    assert!(waited.body.contains("done"));
    let command_json = waited.metadata.command_result_json.expect("command result");
    assert!(command_json.contains("\"kind\":\"command\""));
}

#[test]
fn tty_run_is_unavailable_until_terminal_wiring_lands() {
    let error = block_on(call(
        Input {
            action: Action::Run,
            command: Some("true".to_owned()),
            cwd: None,
            profile: None,
            shell: None,
            tty: true,
            yield_time_ms: 0,
            timeout_ms: None,
            reload: false,
            session_id: None,
            chars: None,
            force: false,
        },
        ShellExecutionContext {
            tool: &context(),
            runtime: Arc::new(Runtime::init(
                None,
                Arc::new(FixedClock::new()),
                Arc::new(FixedTimer::default()),
                TargetOs::Linux,
            )),
            authority: Some(shell_authority(
                "true",
                trogonai_harness_contracts::CommandEnvironment::Legacy,
            )),
            captured_command_host: CapturedCommandHost::Native,
            login_shell: None,
            target_os: TargetOs::Linux,
            max_command_output_bytes: 4096,
            max_tool_result_bytes: 16 * 1024,
            command_timeout_ms: None,
            command_artifacts: None,
            replay_capability: None,
            cancel_flag: None,
            publish_command_result: false,
            publish_tool_result_memory: false,
            result_commit_sink: None,
        },
        None,
    ))
    .expect_err("tty needs terminal wiring");
    let ShellCallError::Unavailable(message) = error else {
        panic!("an unwired terminal is unavailable, not {error}");
    };
    assert!(message.contains("unavailable"));
}

/// An artifact store that keeps in memory whatever a run spills into it.
#[derive(Debug, Default)]
struct Kept {
    written: Arc<Mutex<Vec<u8>>>,
}

#[async_trait]
impl CommandArtifacts for Kept {
    async fn create(&self) -> Result<Box<dyn CommandArtifact + '_>, ArtifactError> {
        Ok(Box::new(KeptFile {
            written: Arc::clone(&self.written),
        }))
    }
}

#[derive(Debug)]
struct KeptFile {
    written: Arc<Mutex<Vec<u8>>>,
}

#[async_trait]
impl CommandArtifact for KeptFile {
    async fn append(&mut self, _stream: Stream, bytes: &[u8]) -> Result<(), ArtifactError> {
        self.written
            .lock()
            .expect("kept artifact poisoned")
            .extend_from_slice(bytes);
        Ok(())
    }

    async fn settle(self: Box<Self>) -> Result<ArtifactFiles, ArtifactError> {
        Ok(ArtifactFiles {
            output_file: "/kept/run.log".to_owned(),
            stdout_file: "/kept/run.stdout.log".to_owned(),
            stderr_file: "/kept/run.stderr.log".to_owned(),
        })
    }
}

#[test]
fn a_captured_run_wired_to_spill_writes_past_its_allowance_to_artifacts() {
    let runtime = Arc::new(Runtime::init(
        Some(Arc::new(ScriptedPipeline::answering(vec![
            PipelineEvent::Wrote {
                stage: 0,
                stream: PipelineStream::Stdout,
                bytes: b"spilled".to_vec(),
            },
            PipelineEvent::Ended {
                completeness: trogonai_harness_host::OutputCompleteness::Complete,
                status: ExitStatus::Code(0),
            },
        ])) as Arc<dyn trogonai_harness_host::PipelineSpawn>),
        Arc::new(FixedClock::new()),
        Arc::new(FixedTimer::default()),
        TargetOs::Linux,
    ));
    let kept = Arc::new(Kept::default());
    let written = Arc::clone(&kept.written);
    let environment = command_environment(
        CapturedCommandHost::Native,
        Some(std::path::Path::new("/bin/bash")),
        None,
        TargetOs::Linux,
    )
    .expect("test environment");
    block_on(call(
        Input {
            action: Action::Run,
            command: Some("printf spilled".to_owned()),
            cwd: Some("/tmp".to_owned()),
            profile: None,
            shell: None,
            tty: false,
            yield_time_ms: 1_000,
            timeout_ms: None,
            reload: false,
            session_id: None,
            chars: None,
            force: false,
        },
        ShellExecutionContext {
            tool: &context(),
            runtime,
            authority: Some(shell_authority("printf spilled", environment)),
            captured_command_host: CapturedCommandHost::Native,
            login_shell: Some(std::path::Path::new("/bin/bash")),
            target_os: TargetOs::Linux,
            max_command_output_bytes: 2,
            max_tool_result_bytes: 16 * 1024,
            command_timeout_ms: None,
            command_artifacts: Some(kept as Arc<dyn CommandArtifacts>),
            replay_capability: None,
            cancel_flag: None,
            publish_command_result: false,
            publish_tool_result_memory: false,
            result_commit_sink: None,
        },
        None,
    ))
    .expect("the shell call runs");
    assert_eq!(written.lock().expect("kept artifact poisoned").as_slice(), b"spilled");
}

#[test]
fn a_fallback_notice_joins_a_run_body_as_one_more_field() {
    let body = with_notice(r#"{"state":"completed"}"#.to_owned(), "files \"run\"");
    let parsed: serde_json::Value = serde_json::from_str(&body).expect("still JSON");
    assert_eq!(parsed["state"], "completed");
    assert_eq!(parsed["notice"], "files \"run\"");
    assert_eq!(with_notice("{}".to_owned(), "n"), r#"{"notice":"n"}"#);
    assert_eq!(with_notice("not json".to_owned(), "n"), "not json");
}
