//! Puts an `ask_user_question` batch to the person at the native interactive
//! terminal, over the same [`WorkerRuntime`] the footer question panel reads.
//!
//! This is the interactive surface's implementation of [`trogonai_harness_agent::question_tool::QuestionAsker`]. This module exists for the one surface that has somebody to ask.
//!
//! [`WorkerRuntime`] already carries a twin entry point for this, [`WorkerRuntime::ask_mcp_elicitation`], which `crate::ask::mcp_bridge::NativeWorkerQuestioner` puts an MCP server's elicitation to the same person through. The two adapters share a shape, not a type.
//!
//! The wait itself is written out here rather than reached through
//! `crate::ask::bridge::wait_for_ask_abandonment`, which folds a deadline and
//! a cancellation flag together for a caller that has both; this caller has
//! only a turn [`CancelToken`] to poll, so the loop below is the smaller of
//! the two things to depend on.

mod constants;

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use constants::CANCEL_POLL_INTERVAL;
use trogonai_harness_agent::question_tool::{Answered, AskFailureError, QuestionAsker};
use trogonai_harness_agent::worker_runtime::WorkerRuntime;
use trogonai_harness_host::{CancelToken, Timer, Tracer};
use trogonai_harness_types::question::QuestionBatchEntry;

/// Puts a batch of questions to the person at the terminal and waits for
/// their answer, or for the turn to be cancelled out from under them.
pub struct NativeWorkerAsker {
    /// The worker the footer question panel reads from.
    pub worker: Arc<Mutex<WorkerRuntime>>,
    /// Asks the UI to draw a frame, so a raised or withdrawn question is noticed.
    pub wake_ui: Arc<dyn Fn() + Send + Sync>,
    /// Paces polls of the turn's cancel token.
    pub timer: Arc<dyn Timer>,
    /// Traces the question batch.
    pub tracer: Arc<Tracer>,
    /// The turn's cancel token; cancelling it withdraws the question.
    pub cancel: CancelToken,
}

#[async_trait]
impl QuestionAsker for NativeWorkerAsker {
    async fn ask(&self, entries: &[QuestionBatchEntry]) -> Result<Answered, AskFailureError> {
        let asked = {
            let mut worker = self.worker.lock().map_err(|_| AskFailureError::Unreachable)?;
            worker.ask_question_batch(entries.to_vec(), self.tracer.as_ref())
        };
        (self.wake_ui)();

        let answers = std::pin::pin!(asked.answers());
        let cancelled = std::pin::pin!(async {
            while !self.cancel.is_cancelled() {
                self.timer.sleep(CANCEL_POLL_INTERVAL).await;
            }
        });
        match futures_util::future::select(answers, cancelled).await {
            futures_util::future::Either::Left((answers, _)) => Ok(match answers {
                Some(labels) => Answered::Given(labels),
                None => Answered::Declined,
            }),
            futures_util::future::Either::Right(((), _)) => {
                // The turn was cancelled while the panel was still up: take
                // the batch back so it does not outlive the turn that asked
                // it, then wake the UI to notice it has gone, the same as the
                // elicitation adapter does on its own abandonment path.
                let withdrawn = self
                    .worker
                    .lock()
                    .is_ok_and(|mut worker| worker.cancel_pending_question_batch());
                if withdrawn {
                    (self.wake_ui)();
                }
                Err(AskFailureError::Interrupted)
            }
        }
    }
}

#[cfg(test)]
mod tests;
