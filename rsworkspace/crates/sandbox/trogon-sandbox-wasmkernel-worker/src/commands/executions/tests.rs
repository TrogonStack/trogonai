use tokio_util::sync::CancellationToken;
use trogon_sandbox_wasmkernel_protocol::RequestId;

use super::*;

fn command() -> RunningCommand {
    RunningCommand {
        request: RequestId::new(1),
        pid: 100,
        ended: CancellationToken::new(),
    }
}

fn id(n: usize) -> ExecutionId {
    ExecutionId::new(format!("execution-{n}"))
}

#[test]
fn a_command_runs_until_its_result_is_there() {
    let executions = Executions::default();
    let command = command();
    let ended = command.ended.clone();
    assert_eq!(executions.poll(&id(0)), PollCommandResponse::NotFound);
    executions.start(id(0), command);
    assert_eq!(executions.poll(&id(0)), PollCommandResponse::Running);
    assert!(!ended.is_cancelled());
    let output = CommandOutput {
        exit_code: 3,
        ..CommandOutput::default()
    };
    executions.finish(&id(0), Ok(output.clone()));
    assert!(ended.is_cancelled());
    // A result can be read more than once.
    for _ in 0..2 {
        assert_eq!(executions.poll(&id(0)), PollCommandResponse::Completed(output.clone()));
    }
}

#[test]
fn only_the_oldest_results_are_forgotten() {
    let executions = Executions::default();
    executions.start(id(0), command());
    for n in 1..=FINISHED_COMMANDS + 1 {
        executions.start(id(n), command());
        executions.finish(&id(n), Ok(CommandOutput::default()));
    }
    assert_eq!(executions.poll(&id(1)), PollCommandResponse::NotFound);
    assert!(matches!(executions.poll(&id(2)), PollCommandResponse::Completed(_)));
    assert_eq!(executions.poll(&id(0)), PollCommandResponse::Running);
}
