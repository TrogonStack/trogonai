mod batch;
mod capture;
mod checkpoint;
mod child;
mod host;
mod http;
mod limits;
mod module;
mod policy;
mod replay;
mod runtime;

pub use batch::{Batch, BatchEntry, JOURNAL_HEADER};
pub use capture::{Capture, CaptureError};
pub use checkpoint::MAX_CHECKPOINT_BYTES;
pub use child::{FunctionName, JsonArgs, PromiseId};
pub use host::{Execution, HostValue, WasmWorker};
pub use http::{
    Body, HttpClient, HttpError, HttpFailure, HttpMethod, HttpOutcome, HttpRequest, HttpResponse,
    HttpStatus, HttpUrl, ReqwestClient, HTTP_FUNCTION,
};
pub use limits::{BatchCap, Fuel, Limits, MemoryCap};
pub use module::{ModuleCache, ModuleHash, MODULE_TAG};
pub use policy::{AddressScope, ByteLimit, HostRule, HostRuleError, HttpDenial, HttpPolicy};
pub use replay::{Attempt, EngineFailure, Outcome, Report};
pub use runtime::{HostInterface, Runtime, RUNTIME_TAG};

use durable_nats_sdk::error::ClientError;

#[derive(Debug, thiserror::Error)]
pub enum WasmError {
    #[error("module does not compile: {0}")]
    Compile(String),
    #[error("module cannot be instantiated: {0}")]
    Instantiate(String),
    #[error("run {run_id} is pinned to module {pinned}, this worker holds {held}")]
    ModuleMismatch {
        run_id: String,
        pinned: ModuleHash,
        held: ModuleHash,
    },
    #[error("guest trapped: {0}")]
    Trap(String),
    #[error("guest exhausted its fuel budget of {0}")]
    FuelExhausted(u64),
    #[error("guest exceeded the memory cap of {cap} bytes by asking for {desired}")]
    MemoryLimit { cap: usize, desired: usize },
    #[error("guest sent child args of {size} bytes, over the cap of {cap}")]
    ChildArgsTooLarge { cap: usize, size: usize },
    #[error("guest sent an http request body of {size} bytes, over the cap of {cap}")]
    HttpRequestTooLarge { cap: usize, size: usize },
    #[error("guest saved a checkpoint of {size} bytes, over the cap of {cap}")]
    CheckpointTooLarge { cap: usize, size: usize },
    #[error("checkpoint uses format {found}, which this worker does not support")]
    UnknownCheckpointFormat { found: u64 },
    #[error("stored checkpoint is not readable byte state")]
    NotAByteCheckpoint,
}

impl From<WasmError> for ClientError {
    fn from(error: WasmError) -> Self {
        match error {
            // Another worker may hold the module or understand the format.
            WasmError::ModuleMismatch { .. } | WasmError::UnknownCheckpointFormat { .. } => {
                ClientError::Transient(error.to_string())
            }
            other => ClientError::Terminal(other.to_string()),
        }
    }
}
