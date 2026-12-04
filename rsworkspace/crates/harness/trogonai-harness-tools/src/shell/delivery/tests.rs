use trogonai_harness_tooling::command_contract::CommandStatus;

use super::*;

#[test]
fn stopped_execution_is_a_successful_observation_without_command_failure_metadata() {
    for status in [CommandStatus::Signal(15), CommandStatus::ExitCode(143)] {
        let snapshot = Snapshot {
            execution_id: "shell-stopped".to_owned(),
            command: "sleep 60".to_owned(),
            cwd: "/tmp".to_owned(),
            retained: true,
            state: SnapshotState::Stopped(Some(status)),
            backend: trogonai_harness_tooling::managed_execution_contract::Backend::Captured,
            persistence: trogonai_harness_tooling::managed_execution_contract::Persistence::Process,
            output_delta: Vec::new(),
            output_truncated: false,
            output_incomplete: false,
            duration_ms: None,
            output_file: None,
            output_framed_bytes: 0,
            stdout_bytes: 0,
            stderr_bytes: 0,
            error_name: None,
        };
        let mut metadata = PublishedMetadata::default();
        publish_snapshot_metadata(&snapshot, true, false, &mut metadata);
        let memory = metadata.tool_result_memory.expect("memory was requested");
        assert!(memory.command_process().is_none());
    }
}
