use serde::{Deserialize, Serialize};

use crate::{GuestPath, PayloadCarrier, ProtocolVersion, RequestId, RunRequest, Who};

/// What the worker tells the host.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkerMessage {
    /// The first message, and only the first.
    Hello { version: ProtocolVersion },
    /// Answered by [`HostMessage::Started`](crate::HostMessage::Started), any number of
    /// [`HostMessage::Output`](crate::HostMessage::Output) and one
    /// [`HostMessage::Exited`](crate::HostMessage::Exited), or by an error.
    Run(RunRequest),
    /// Ends the run `id` and its process group. The run's own `Exited` is the answer. A run that has already ended,
    /// and any other request, ignores it.
    Kill { id: RequestId },
    /// Answered by [`HostMessage::File`](crate::HostMessage::File).
    ReadFile { id: RequestId, path: GuestPath, who: Who },
    /// Replaces the file with the frame's payload. Its directory must exist. Answered by
    /// [`HostMessage::Written`](crate::HostMessage::Written).
    WriteFile { id: RequestId, path: GuestPath, who: Who },
    /// Saves the running sandbox, which runs on. Answered by [`HostMessage::Saved`](crate::HostMessage::Saved).
    Save { id: RequestId },
}

impl PayloadCarrier for WorkerMessage {
    fn carries_payload(&self) -> bool {
        matches!(self, Self::Run(_) | Self::WriteFile { .. })
    }
}
