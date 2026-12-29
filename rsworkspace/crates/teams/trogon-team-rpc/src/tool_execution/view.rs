use super::ExecutionIdentity;
use anyhow::{Result, anyhow, bail, ensure};
use trogonai_proto::teams::SessionToolPermission;

/// Bound approval captured from an approved RPC view before a single Consume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct BoundApproval {
    pub(super) request_id: String,
    pub(super) revision: u64,
    pub(super) expires_at_ms: u64,
}

/// Validated fields from a SessionToolPermission response used for closed binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PermissionView<'a> {
    pub(super) request_id: &'a str,
    handoff_id: &'a str,
    operation_id: &'a str,
    pub(super) revision: u64,
    pub(super) expires_at_ms: u64,
    state: &'a str,
    decision: Option<&'a str>,
    operation_name: &'a str,
    operation_sha256: &'a [u8],
    arguments_sha256: &'a [u8],
}

pub(super) enum ApprovalProgress {
    Pending,
    Approved,
}

/// Map a validated Get view to approval progress. Never authorizes execution.
pub(super) fn classify_approval(view: PermissionView<'_>, now_ms: u64) -> Result<ApprovalProgress> {
    ensure!(
        match view.state {
            "pending" => view.revision == 1 && view.decision.is_none(),
            "approved" => view.revision == 2 && view.decision == Some("approve_once"),
            "expired" => matches!(view.revision, 1 | 2) && view.decision.is_none(),
            "denied" => view.revision == 2 && view.decision == Some("deny"),
            "withdrawn" => matches!(view.revision, 2 | 3) && view.decision.is_none(),
            "consumed" => view.revision == 3 && view.decision.is_none(),
            _ => false,
        },
        "invalid tool permission revision"
    );
    match view.state {
        "pending" => {
            if view.expires_at_ms <= now_ms {
                bail!("tool permission expired");
            }
            Ok(ApprovalProgress::Pending)
        }
        "approved" => {
            if view.expires_at_ms <= now_ms {
                bail!("tool permission expired");
            }
            Ok(ApprovalProgress::Approved)
        }
        "denied" => bail!("tool permission denied"),
        "expired" => bail!("tool permission expired"),
        "withdrawn" => bail!("tool permission withdrawn"),
        "consumed" => bail!("tool permission already consumed"),
        _ => bail!("unrecognized tool permission status"),
    }
}

/// Bind an approved view to the trusted executor before Consume.
pub(super) fn bind_for_consume(
    view: PermissionView<'_>,
    trusted: &ExecutionIdentity,
    request_id: &str,
    now_ms: u64,
) -> Result<BoundApproval> {
    bind_trusted_identity(view, trusted)?;
    ensure!(view.request_id == request_id, "stale tool permission response");
    ensure!(view.state == "approved", "tool permission not approved");
    ensure!(
        view.decision == Some("approve_once"),
        "tool permission not approve_once"
    );
    ensure!(view.revision == 2, "invalid approval revision");
    ensure!(view.expires_at_ms > now_ms, "tool permission expired");
    Ok(BoundApproval {
        request_id: view.request_id.to_owned(),
        revision: view.revision,
        expires_at_ms: view.expires_at_ms,
    })
}

/// Require an unambiguous consumed RPC response matching the pre-consume binding.
pub(super) fn match_consumed(
    view: PermissionView<'_>,
    trusted: &ExecutionIdentity,
    bound: &BoundApproval,
) -> Result<()> {
    bind_trusted_identity(view, trusted)?;
    ensure!(view.request_id == bound.request_id, "mismatched consumed request");
    ensure!(
        view.expires_at_ms == bound.expires_at_ms,
        "changed tool permission expiry"
    );
    ensure!(view.state == "consumed", "tool permission not consumed");
    ensure!(view.decision.is_none(), "stale consumed decision");
    ensure!(bound.revision == 2 && view.revision == 3, "invalid consumed revision");
    Ok(())
}

pub(super) fn bind_trusted_identity(view: PermissionView<'_>, trusted: &ExecutionIdentity) -> Result<()> {
    ensure!(view.handoff_id == trusted.handoff_id, "stale tool permission handoff");
    ensure!(
        view.operation_id == trusted.operation_id,
        "stale tool permission operation"
    );
    ensure!(
        view.operation_name == trusted.operation_name,
        "changed tool permission name"
    );
    ensure!(
        view.operation_sha256 == trusted.operation_sha256.as_slice(),
        "changed tool operation digest"
    );
    ensure!(
        view.arguments_sha256 == trusted.arguments_sha256.as_slice(),
        "changed tool argument digest"
    );
    Ok(())
}

pub(super) fn validate_trusted(trusted: &ExecutionIdentity) -> Result<()> {
    ensure!(!trusted.operation_id.is_empty(), "missing trusted operation id");
    ensure!(!trusted.handoff_id.is_empty(), "missing trusted handoff");
    ensure!(!trusted.operation_name.is_empty(), "missing trusted operation name");
    Ok(())
}

pub(super) fn permission_view(permission: &SessionToolPermission) -> Result<PermissionView<'_>> {
    let operation_sha256 = permission
        .operation_sha256
        .as_deref()
        .filter(|value| value.len() == 32)
        .ok_or_else(|| anyhow!("invalid tool operation digest"))?;
    let arguments_sha256 = permission
        .arguments_sha256
        .as_deref()
        .filter(|value| value.len() == 32)
        .ok_or_else(|| anyhow!("invalid tool argument digest"))?;
    Ok(PermissionView {
        request_id: permission
            .request_id
            .as_deref()
            .filter(|value| !value.is_empty())
            .ok_or_else(|| anyhow!("invalid tool permission request ID"))?,
        handoff_id: permission
            .handoff_id
            .as_deref()
            .filter(|value| !value.is_empty())
            .ok_or_else(|| anyhow!("invalid tool permission handoff"))?,
        operation_id: permission
            .operation_id
            .as_deref()
            .filter(|value| !value.is_empty())
            .ok_or_else(|| anyhow!("invalid tool permission operation"))?,
        revision: permission
            .revision
            .filter(|value| *value > 0)
            .ok_or_else(|| anyhow!("invalid tool permission revision"))?,
        expires_at_ms: permission
            .expires_at_ms
            .filter(|value| *value > 0)
            .ok_or_else(|| anyhow!("invalid tool permission expiry"))?,
        state: permission
            .state
            .as_deref()
            .filter(|value| !value.is_empty())
            .ok_or_else(|| anyhow!("unrecognized tool permission status"))?,
        decision: permission.decision.as_deref(),
        operation_name: permission
            .operation_name
            .as_deref()
            .filter(|value| !value.is_empty())
            .ok_or_else(|| anyhow!("invalid tool permission name"))?,
        operation_sha256,
        arguments_sha256,
    })
}

#[cfg(test)]
mod tests;
