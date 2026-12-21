//! Running one subagent's turn: the turn context, the service seam, and the
//! owner that supervises live children.
//!
//! `trogonai-harness-agent` already reached `trogonai-harness-subagent` through `trogonai-harness-tools`; hosting these
//! here only makes that edge direct. The reverse edge would be a cycle, which
//! is what forced the split rather than a preference about where code reads
//! best.

pub mod owner;
pub mod services;
pub mod tool_host_runtime;
pub mod turn_context;
