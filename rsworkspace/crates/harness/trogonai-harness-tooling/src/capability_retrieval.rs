//! Re-exported from [`trogonai_harness_text::capability_retrieval`].
//!
//! BM25 ranking for capability search lives in `trogonai-harness-text` so `trogonai-harness-mcp` tool
//! search can call [`retrieve`](trogonai_harness_text::capability_retrieval::retrieve) without
//! depending on this crate.

pub use trogonai_harness_text::capability_retrieval::*;
