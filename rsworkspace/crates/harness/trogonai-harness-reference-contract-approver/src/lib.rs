#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

//! `contract-approver` guest: a reference policy for contracts the model
//! proposes.
//!
//! The model may draft its own definition of done; this decides whether the
//! draft may hold the run. It reads only the draft: the world imports nothing,
//! so the decision cannot depend on the workspace, the network or the time of
//! day. Teams replace it with their own policy behind the same interface.
//!
//! The policy is a plain module so it is tested natively; only the bindings
//! need the component target.

#![deny(unsafe_code)]

mod constants;
pub mod policy;

#[cfg(target_arch = "wasm32")]
mod guest;
