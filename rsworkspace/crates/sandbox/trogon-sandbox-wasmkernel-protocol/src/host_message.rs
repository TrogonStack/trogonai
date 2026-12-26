use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use trogon_sandbox_contract::{Digest, OutputStream};

use crate::{Capacities, ErrorCode, Exited, Opened, PayloadCarrier, ProtocolVersion, RequestId};

/// What the host tells the worker.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum HostMessage {
    /// The first message, sent before the sandbox starts.
    Hello {
        version: ProtocolVersion,
    },
    /// The sandbox runs and takes requests.
    Ready {
        opened: Opened,
        capacities: Capacities,
    },
    /// The run `id` has its process in the guest. `pid` is also the id of the process group the run's programs share
    /// unless they leave it.
    Started {
        id: RequestId,
        pid: u32,
    },
    /// The frame's payload is the next bytes of one stream of the run `id`.
    Output {
        id: RequestId,
        stream: OutputStream,
    },
    Exited(Exited),
    /// The frame's payload is the file's content.
    File {
        id: RequestId,
    },
    Written {
        id: RequestId,
    },
    /// The saved state is `file` on the host's file system. A later host starts from it when given the same digest.
    Saved {
        id: RequestId,
        file: PathBuf,
        sha256: Digest,
        bytes: u64,
    },
    /// The request `id` failed. Without an id the host itself failed and exits.
    Error {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<RequestId>,
        code: ErrorCode,
        message: String,
    },
}

impl PayloadCarrier for HostMessage {
    fn carries_payload(&self) -> bool {
        matches!(self, Self::Output { .. } | Self::File { .. })
    }
}
