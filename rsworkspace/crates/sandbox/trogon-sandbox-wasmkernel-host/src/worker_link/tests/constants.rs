use trogon_sandbox_wasmkernel_protocol::{ProtocolVersion, RequestId, WorkerMessage};

pub(super) const HELLO: WorkerMessage = WorkerMessage::Hello {
    version: ProtocolVersion::CURRENT,
};
pub(super) const SAVE: WorkerMessage = WorkerMessage::Save { id: RequestId::new(1) };
