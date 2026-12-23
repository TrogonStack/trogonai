#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        acyclic_modules,
        reason = "the connector control plane is one cohesive aggregate: admin page cursors share admin scope, and authorization attempts, consent, runtime, provisioning, and admission share their authoritative records and route types"
    )
)]

//! Native Connector catalog, provider administration, and onboarding control.
//!
//! The runtime is split by authority: the platform catalog owns immutable
//! Connector releases, ProviderApp streams own client registrations, and the
//! onboarding control plane reserves Connections before custody qualification.

pub mod admin;
pub mod admin_requests;
pub mod authorization_attempts;
pub mod catalog;
pub mod clients;
pub mod connection_control;
pub mod connection_control_runtime;
pub mod connection_grant_writer;
pub mod connection_grants;
pub mod connection_permissions;
pub mod connection_permissions_writer;
pub mod connections;
pub mod consent_control;
pub mod consent_custody;
pub mod consent_redirect;
pub mod consent_runtime;
mod control_wire;
pub mod egress_permissions;
pub mod host;
pub mod onboarding;
pub mod operator_admission;
mod page_cursor_key;
pub mod project_roles;
mod projection_cursor;
mod projection_update;
pub mod provider_account_claims;
pub mod provider_apps;
mod provisioning;
pub mod runtime;
pub mod static_submission_sealing;
pub mod transport;

pub use consent_runtime::{ConsentRuntime, ConsentRuntimeConfig, ConsentRuntimeError};
pub use page_cursor_key::{PageCursorError, PageCursorKey};
pub use projection_update::ProjectionUpdateError;
pub use provisioning::{ProvisioningError, ProvisioningWrite};
