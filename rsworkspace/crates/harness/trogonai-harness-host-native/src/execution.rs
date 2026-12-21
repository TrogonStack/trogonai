//! Direct execution through the same bounded contract as isolated environments.

use async_trait::async_trait;
use futures_util::StreamExt;
use trogonai_harness_host::{
    ExecutionBackend, ExecutionError, ExecutionOutcome, ExecutionRequest, Pipeline, PipelineEvent, PipelineSpawn,
    PipelineStream, ProcessError, ProcessOutput,
};

use crate::NativeProcessSpawn;

/// The caller deliberately chose to run commands on this machine.
#[derive(Debug, Default)]
pub struct DirectExecution;

#[async_trait]
impl ExecutionBackend for DirectExecution {
    async fn execute(&self, request: ExecutionRequest) -> Result<ExecutionOutcome<ProcessOutput>, ExecutionError> {
        if request.cancel.is_cancelled() {
            return Err(ExecutionError::Cancelled);
        }
        let mut pipeline = Pipeline::of(vec![request.command.clone()]).stopped_by(request.cancel);
        pipeline.deadline = request.command.timeout;
        pipeline.input = request.command.stdin;
        let mut events = match NativeProcessSpawn::new().start(pipeline).await {
            Ok(events) => events,
            Err(_) => return Ok(ExecutionOutcome::RequestNotDelivered),
        };
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        while let Some(event) = events.next().await {
            match event {
                Ok(PipelineEvent::Wrote { stream, bytes, .. }) => {
                    if stdout.len().saturating_add(stderr.len()).saturating_add(bytes.len()) > request.output_limit {
                        return Err(ExecutionError::OutputLimit);
                    }
                    match stream {
                        PipelineStream::Stdout => stdout.extend(bytes),
                        PipelineStream::Stderr => stderr.extend(bytes),
                    }
                }
                Ok(PipelineEvent::Ended { status, .. }) => {
                    return Ok(ExecutionOutcome::Ran(ProcessOutput {
                        completeness: trogonai_harness_host::OutputCompleteness::Complete,
                        status,
                        stdout,
                        stderr,
                    }));
                }
                Err(ProcessError::Cancelled) => return Err(ExecutionError::Cancelled),
                Err(ProcessError::Timeout(_)) => return Err(ExecutionError::TimedOut),
                Err(error) => return Err(ExecutionError::DeliveryUnknown(error.to_string())),
            }
        }
        Err(ExecutionError::DeliveryUnknown(
            "direct command ended without a result".into(),
        ))
    }
}

#[cfg(test)]
mod tests;
