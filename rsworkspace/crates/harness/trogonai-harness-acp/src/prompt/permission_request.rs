//! The question a client is asked before a tool call runs.
//!
//! The type lives in [`crate::wire`], where each revision spells it; this
//! path stays because it is public.

pub use crate::wire::PermissionPrompt;
