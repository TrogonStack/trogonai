//! Agent Vault domain (ADR#0119): person-owned items an agent uses without ever
//! holding the plaintext. Four decider streams (vault, item, grant, attempt),
//! their value objects, the evidence cross-stream commands carry, and pure
//! read-model folds.
//!
//! The crate holds no plaintext, PAN, CVV or profile field value anywhere. A
//! secret is named by a [`domain::SecretRef`], a card by a
//! [`domain::ProcessorTokenRef`], a contact by a [`domain::ProfileId`].
//!
//! Authorization is the service layer's job: it maps each command to the role
//! that may send it, as `trogon-files-domain` does with
//! `trogon_decider_runtime::CommandAuthorizer`.
#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        acyclic_modules,
        reason = "event evidence is intentionally shared by the item and grant streams"
    )
)]

pub mod attempt;
pub mod constants;
pub mod domain;
pub mod evidence;
pub mod grant;
pub mod item;
pub mod read_models;
pub mod vault;

#[cfg(test)]
mod test_support;

/// Structural check that no event, state or view can carry plaintext: every
/// field name in their debug output is checked against a deny-list of names a
/// secret value would travel under.
#[cfg(test)]
mod no_plaintext_tests;
