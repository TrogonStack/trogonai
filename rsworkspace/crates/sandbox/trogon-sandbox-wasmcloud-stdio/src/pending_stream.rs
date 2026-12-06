use wit_bindgen::rt::async_support::{FutureWriter, StreamReader};

use crate::bindings::wasi::cli::types::ErrorCode;
use crate::stream_kind::StreamKind;

/// A stream the guest handed over that `serve` has yet to drain.
pub struct PendingStream {
    pub rx: StreamReader<u8>,
    pub done: FutureWriter<Result<(), ErrorCode>>,
    pub kind: StreamKind,
}
