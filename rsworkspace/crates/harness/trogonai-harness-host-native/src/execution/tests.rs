use super::*;
use trogonai_harness_host::{CancelToken, Command, ExitStatus};

#[test]
fn a_direct_backend_reports_results_without_choosing_an_alternate_executor() {
    let request = ExecutionRequest {
        command: Command::new("/bin/sh").arg("-c").arg("printf direct"),
        cancel: CancelToken::new(),
        output_limit: 100,
    };
    let ExecutionOutcome::Ran(result) = futures_executor::block_on(DirectExecution.execute(request)).expect("result")
    else {
        panic!("ran")
    };
    assert_eq!(result.status, ExitStatus::Code(0));
    assert_eq!(result.stdout, b"direct");
}
