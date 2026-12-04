//! The choices a client is offered when a tool call needs permission.
//!
//! The type lives in [`crate::wire`] beside the question it is offered on;
//! this path stays because embedders name it here.

pub use crate::wire::PermissionOption;
