//! Decode a worker or handoff inventory from the operator's JSON input.
//!
//! Named source fields bind each grant to an independently pinned principal.
//! [`RegistryAssignmentPins::validate_principals`] checks kinds, distinct
//! grants and the Session, plan and attempt joins.

use serde::Deserialize;
use trogon_identity_types::SubjectPrincipal;
use trogon_model_access::provider_connection::validation::session::{RegistryAssignmentPins, SupervisedSessionScope};
use trogon_secrets_client::TenantAccount;

use super::{
    LaunchBody, PrimaryBody, PrincipalBody, SourceBody, invalid, launch, primary, principal, reject_duplicates,
    session_key, source,
};

type CheckedAssignment = (RegistryAssignmentPins, SubjectPrincipal);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Assignment {
    tenant: String,
    namespace: String,
    session_id: String,
    launch: LaunchBody,
    primary: PrimaryBody,
    executor: PrincipalBody,
    outcome_writer: PrincipalBody,
    sources: NamedSources,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NamedSources {
    executor: SourceBody,
    reader: SourceBody,
    outcome_writer: SourceBody,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Handoff {
    sender: Assignment,
    recipient: Assignment,
}

/// Parse one exact registry assignment record for the authenticated CLI tenant.
pub(in crate::session_approval) fn parse_assignment(
    input: &[u8],
    tenant: &TenantAccount,
) -> Result<CheckedAssignment, super::super::SessionApprovalError> {
    reject_duplicates(input)?;
    let body: Assignment = serde_json::from_slice(input).map_err(|_| invalid())?;
    assignment_pins(body, tenant)
}

/// Parse sender and recipient assignment records for one managed handoff.
///
/// Both sides must satisfy assignment validation for the authenticated tenant
/// and must use distinct Session keys.
pub(in crate::session_approval) fn parse_handoff(
    input: &[u8],
    tenant: &TenantAccount,
) -> Result<(CheckedAssignment, CheckedAssignment), super::super::SessionApprovalError> {
    reject_duplicates(input)?;
    let body: Handoff = serde_json::from_slice(input).map_err(|_| invalid())?;
    let sender = assignment_pins(body.sender, tenant)?;
    let recipient = assignment_pins(body.recipient, tenant)?;
    if sender.0.scope.key == recipient.0.scope.key {
        return Err(invalid());
    }
    Ok((sender, recipient))
}

fn assignment_pins(
    body: Assignment,
    tenant: &TenantAccount,
) -> Result<CheckedAssignment, super::super::SessionApprovalError> {
    if body.tenant != tenant.as_str() {
        return Err(invalid());
    }
    let key = session_key(&body.namespace, &body.session_id)?;
    let executor = principal(&body.executor)?;
    let outcome_writer = principal(&body.outcome_writer)?;
    let launch_pins = launch(tenant, key.clone(), body.launch)?;
    let access = primary(tenant, key.clone(), body.primary)?;
    let executor_source = source(tenant, key.clone(), body.sources.executor)?;
    let reader_source = source(tenant, key.clone(), body.sources.reader)?;
    let outcome_source = source(tenant, key.clone(), body.sources.outcome_writer)?;
    if executor_source.caller != executor
        || reader_source.caller != access.reader
        || outcome_source.caller != outcome_writer
    {
        return Err(invalid());
    }
    let pins = RegistryAssignmentPins {
        scope: SupervisedSessionScope {
            tenant: tenant.clone(),
            key,
            caller: executor,
        },
        launch: launch_pins,
        access,
        sources: [executor_source, reader_source, outcome_source],
    };
    pins.validate_principals(&outcome_writer).map_err(|_| invalid())?;
    Ok((pins, outcome_writer))
}
