//! Derive journal holder pins from trusted handoff workers before storage I/O.

#[cfg(test)]
mod tests;

use trogon_credential_domain::RuntimeServiceId;
use trogon_identity_types::{PrincipalKind, SubjectPrincipal};
use trogon_model_access::provider_connection::validation::session::SupervisedSessionScope;
use trogon_secrets_client::{RuntimeService, TenantAccount};

use super::error::HandoffJournalConfigError;
use super::pins::{HandoffJournalPins, JournalIssuers};

#[derive(Clone, Copy)]
pub(super) struct WorkerIdentity<'a> {
    pub scope: &'a SupervisedSessionScope,
    pub tenant: &'a TenantAccount,
    pub writer: &'a SubjectPrincipal,
}

pub(super) fn pins_from_workers(
    sender: WorkerIdentity<'_>,
    recipient: WorkerIdentity<'_>,
    issuers: JournalIssuers,
) -> Result<HandoffJournalPins, HandoffJournalConfigError> {
    if sender.scope.tenant != recipient.scope.tenant
        || sender.scope.key == recipient.scope.key
        || sender.tenant != &sender.scope.tenant
        || recipient.tenant != &recipient.scope.tenant
    {
        return Err(HandoffJournalConfigError::Pins);
    }
    let pins = HandoffJournalPins {
        tenant: sender.scope.tenant.clone(),
        primary_xkey: issuers.primary,
        recovery_xkey: issuers.recovery,
        sender: runtime_service(sender.writer)?,
        recipient: runtime_service(recipient.writer)?,
    };
    pins.validate()?;
    Ok(pins)
}

fn runtime_service(writer: &SubjectPrincipal) -> Result<RuntimeService, HandoffJournalConfigError> {
    if writer.kind() != PrincipalKind::Service {
        return Err(HandoffJournalConfigError::Pins);
    }
    let id = RuntimeServiceId::new(writer.id().as_str()).map_err(|_| HandoffJournalConfigError::Pins)?;
    let service = RuntimeService::new(&id).map_err(|_| HandoffJournalConfigError::Pins)?;
    if service.principal() != writer {
        return Err(HandoffJournalConfigError::Pins);
    }
    Ok(service)
}
