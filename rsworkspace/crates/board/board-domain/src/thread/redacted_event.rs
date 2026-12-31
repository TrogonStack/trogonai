use std::ops::Deref;

use serde::{Deserialize, Serialize, Serializer};
use trogonai_board_threads_proto::threads::{ThreadChangeCase, v1::ThreadEvent};

/// A thread event without the fields its readers must not see.
///
/// Converting from a [`ThreadEvent`] is the only way to build one, and it redacts. A change to the event, such as
/// loading its current message from state, has to convert again.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(from = "ThreadEvent")]
pub struct RedactedThreadEvent(ThreadEvent);

impl RedactedThreadEvent {
    pub fn into_inner(self) -> ThreadEvent {
        self.0
    }
}

impl Deref for RedactedThreadEvent {
    type Target = ThreadEvent;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Serialize for RedactedThreadEvent {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

impl From<ThreadEvent> for RedactedThreadEvent {
    fn from(mut event: ThreadEvent) -> Self {
        event.receipt = Default::default();
        if let Some(completion) = event.completed_mut() {
            // The issue can have a different audience from the task.
            completion.outputs = Default::default();
        }
        if let Some(task) = event.task.as_option_mut() {
            task.redact_claim_token_hash();
            task.observed_positions.clear();
        }
        match event.change.as_option_mut().and_then(|change| change.change.as_mut()) {
            Some(ThreadChangeCase::AttachmentLinked(linked)) => {
                linked.file_import_id.clear();
                linked.claim_check = Default::default();
            }
            Some(ThreadChangeCase::AttachmentUnavailable(unavailable)) => unavailable.file_import_id.clear(),
            // Transfers have their own audience.
            Some(ThreadChangeCase::TransferFenceAcquired(fence)) => fence.transfer_id.clear(),
            Some(ThreadChangeCase::TransferFenceReleased(fence)) => fence.transfer_id.clear(),
            Some(ThreadChangeCase::TransferFenceDeclined(fence)) => fence.transfer_id.clear(),
            _ => {}
        }
        let content = event
            .message
            .as_option_mut()
            .and_then(|message| message.content.as_option_mut());
        for attachment in content.into_iter().flat_map(|content| &mut content.attachments) {
            // Readers download through Board, so where the bytes live and who uploaded them stay private.
            attachment.source = None;
            attachment.uploader = Default::default();
        }
        Self(event)
    }
}

#[cfg(test)]
mod tests;
