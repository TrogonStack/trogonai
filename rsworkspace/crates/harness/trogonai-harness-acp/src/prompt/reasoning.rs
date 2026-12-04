//! Reasoning chunks the model streams apart from its answer.

use crate::prompt::context::AcpContext;

impl<Transport> AcpContext<Transport> {
    /// Sends one piece of the model's reasoning to the client.
    pub fn push_reasoning_delta(&self, delta: &str) {
        let message_id = self.thought_message_id();
        let _ = self.send_observed_update(
            trogonai_harness_output::session_event::SessionEvent::ReasoningChunk { text: delta.to_owned() },
            super::session_event::Presentation {
                message_id: &message_id,
                ..Default::default()
            },
        );
    }
}

#[cfg(test)]
mod tests;
