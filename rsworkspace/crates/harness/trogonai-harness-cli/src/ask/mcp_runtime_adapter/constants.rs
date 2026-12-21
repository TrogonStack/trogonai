//! Constants for the `ask::mcp_runtime_adapter` module.

use super::NoReaderFinish;

/// The one [`NoReaderFinish`], borrowable for `'static`.
pub static NO_READER_FINISH: NoReaderFinish = NoReaderFinish;
