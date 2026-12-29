//! Offline export of tenant-scoped attempt-approval JetStream shapes.
//!
//! Operators print stream config or one role's publish/subscribe grants. This
//! command never opens NATS, reads credentials, or mutates a deployment.

use std::io::Write;

use serde::Serialize;
use trogon_model_access::provider_connection::validation::session::{ApprovalPermissions, approval_stream_config};
use trogon_secrets_client::TenantAccount;

use crate::cli::SessionApprovalOutput;

#[derive(Debug, thiserror::Error)]
pub(crate) enum SessionApprovalConfigError {
    #[error("invalid tenant account")]
    InvalidTenant,
    #[error("approval subject exceeds the broker limit")]
    SubjectTooLong,
    #[error("could not encode session approval configuration")]
    Encode(#[source] serde_json::Error),
    #[error("could not write session approval configuration")]
    Write(#[source] std::io::Error),
}

#[derive(Serialize)]
struct RoleGrants<'a> {
    publish_allow: &'a [String],
    subscribe_allow: &'a [String],
    custom_inbox_prefix: &'a str,
}

/// Print JSON for `--output` to stdout. Fail closed on an invalid tenant.
pub(crate) fn run(tenant: &str, output: SessionApprovalOutput) -> Result<(), SessionApprovalConfigError> {
    let json = render(tenant, output)?;
    let mut stdout = std::io::stdout().lock();
    stdout
        .write_all(&json)
        .and_then(|()| stdout.write_all(b"\n"))
        .map_err(SessionApprovalConfigError::Write)
}

fn render(tenant: &str, output: SessionApprovalOutput) -> Result<Vec<u8>, SessionApprovalConfigError> {
    let tenant = TenantAccount::parse(tenant).map_err(|_| SessionApprovalConfigError::InvalidTenant)?;
    match output.role() {
        None => serde_json::to_vec(&approval_stream_config(&tenant)).map_err(SessionApprovalConfigError::Encode),
        Some(role) => {
            let grants =
                ApprovalPermissions::for_role(&tenant, role).map_err(|_| SessionApprovalConfigError::SubjectTooLong)?;
            serde_json::to_vec(&RoleGrants {
                publish_allow: grants.publish_allow(),
                subscribe_allow: grants.subscribe_allow(),
                custom_inbox_prefix: grants.inbox_prefix(),
            })
            .map_err(SessionApprovalConfigError::Encode)
        }
    }
}

#[cfg(test)]
mod tests;
