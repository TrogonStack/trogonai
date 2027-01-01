//! Activate a pending connection from a validator's receipt and custody inventory.
//! This workload needs read-only access to both and no credential release authority.

use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::time::Duration;

use grpc_nats_micro::{ContentType, ServiceFault};
use serde::Deserialize;
use trogon_decider_runtime::{CommandId, StreamPosition};
use trogon_model_access::provider_connection::{
    commands::{
        ActivateProviderConnection, ProviderConnectionState,
        domain::{ProviderConnectionId, ProviderValidationId},
    },
    credential_release::ModelCredentialBinding,
    custody_inventory::{CustodyInventoryError, ProviderCustodyInventory},
    management::{
        ProviderConnectionManagement, ProviderConnectionManagementError as Error, ProviderConnectionSnapshot,
    },
    validation::{ProviderValidationReceiptError as ReceiptError, ProviderValidationReceipts},
};
use trogonai_base_proto::google::rpc::Code;
use trogonai_model_access_proto::provider_connections::state::v1alpha1::state::State;
use trogonai_model_access_proto::provider_management::v1alpha1::{
    ActivateConnectionRequest as Request, ActivateConnectionResponse as Confirmation,
};

use crate::connection_status::{Grant, PREFIX, STREAM, valid_scope};
use crate::constants::ACTIVATION_METHOD;
use crate::model_request::Route;
use crate::settings_rpc::{self, Caller, SettingsError, fault, unavailable};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    activations: Vec<Grant>,
}

impl Policy {
    async fn load(path: &Path) -> Result<Self, SettingsError> {
        let policy: Self = settings_rpc::load_policy(path).await?;
        for grant in &policy.activations {
            grant.validate()?;
        }
        Ok(policy)
    }
}

struct Activations {
    access: PathBuf,
    management: ProviderConnectionManagement,
    receipts: ProviderValidationReceipts,
    inventory: ProviderCustodyInventory,
}

fn denied() -> ServiceFault {
    fault(Code::PERMISSION_DENIED, "connection activation denied")
}

fn ineligible() -> ServiceFault {
    fault(Code::FAILED_PRECONDITION, "connection cannot be activated")
}

fn conflict() -> ServiceFault {
    fault(Code::ABORTED, "refresh connection status")
}

fn failed(error: Error) -> ServiceFault {
    match error {
        Error::Denied => denied(),
        Error::CommandConflict | Error::RevisionConflict { .. } => conflict(),
        Error::Activate(_) | Error::ReceiptExpired => ineligible(),
        _ => unavailable(),
    }
}

pub(crate) fn parse(request: &Request) -> Option<(CommandId, StreamPosition, ProviderValidationId)> {
    if !valid_scope(&request.parent_node_id, &request.connection_id)
        || request.validation_id.len() != 64
        || !request
            .validation_id
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    Some((
        settings_rpc::command_id(&request.command_id)?,
        StreamPosition::new(NonZeroU64::new(request.expected_revision)?),
        ProviderValidationId::parse(&request.validation_id).ok()?,
    ))
}

pub(crate) fn matches(request: &Request, confirmation: &Confirmation) -> bool {
    confirmation.command_id == request.command_id
        && confirmation.connection_id == request.connection_id
        && confirmation.parent_node_id == request.parent_node_id
        && confirmation.validation_id == request.validation_id
        && confirmation.revision > request.expected_revision
}

fn in_scope(state: &ProviderConnectionState, request: &Request) -> bool {
    matches!(state.state.as_ref(), Some(State::Present(current))
        if current.configuration.parent.value == request.parent_node_id && current.id.value == request.connection_id)
}

impl Activations {
    async fn authorize(&self, caller: &Caller, request: &Request) -> Result<(), ServiceFault> {
        let policy = Policy::load(&self.access).await.map_err(|_| unavailable())?;
        if !policy
            .activations
            .iter()
            .any(|grant| grant.allows(caller, &request.parent_node_id, &request.connection_id))
        {
            return Err(denied());
        }
        Ok(())
    }

    async fn snapshot(
        &self,
        caller: &Caller,
        request: &Request,
        connection: &ProviderConnectionId,
    ) -> Result<ProviderConnectionSnapshot, ServiceFault> {
        self.authorize(caller, request).await?;
        let snapshot = self.management.read(&caller.tenant, connection).await.map_err(failed)?;
        if !in_scope(&snapshot.state, request) {
            return Err(denied());
        }
        Ok(snapshot)
    }

    async fn activate(
        &self,
        caller: &Caller,
        request: &Request,
        connection: &ProviderConnectionId,
        command_id: CommandId,
        expected: StreamPosition,
        validation_id: &ProviderValidationId,
    ) -> Result<StreamPosition, ServiceFault> {
        let snapshot = self.snapshot(caller, request, connection).await?;
        // A committed delivery can be confirmed after its dispatch deadline.
        // Establish the registered parent before looking for such a delivery.
        if let Some(revision) = self
            .management
            .recover_activation(&caller.tenant, connection, command_id, expected, validation_id)
            .await
            .map_err(failed)?
        {
            return Ok(revision);
        }
        if snapshot.revision != Some(expected) {
            return Err(conflict());
        }
        let receipt = self
            .receipts
            .verify(&caller.tenant, &snapshot.state, expected, validation_id)
            .await
            .map_err(|error| match error {
                ReceiptError::NotFound
                | ReceiptError::Expired
                | ReceiptError::Mismatch
                | ReceiptError::InvalidId
                | ReceiptError::Malformed
                | ReceiptError::Integrity => ineligible(),
                _ => unavailable(),
            })?;
        let pin = receipt.credential_pin().ok_or_else(ineligible)?.clone();
        let expires_at = receipt.expires_at();
        let validation = receipt.into_validation();
        let evidence = validation.evidence();
        let Some(State::Present(record)) = snapshot.state.state.as_ref() else {
            return Err(ineligible());
        };
        let [offering] = record.configuration.allowed_models.as_slice() else {
            return Err(ineligible());
        };
        let route = Route {
            tenant: caller.tenant.clone(),
            connection_id: evidence.connection_id.clone(),
            binding: ModelCredentialBinding::new(
                caller.tenant.clone(),
                evidence.connection_id.clone(),
                evidence.binding_id.clone(),
            ),
            model: offering.identifier.value.clone(),
        };
        let mappings = self
            .inventory
            .resolve(&route.binding, &snapshot.state)
            .await
            .map_err(|error| match error {
                CustodyInventoryError::Denied => ineligible(),
                _ => unavailable(),
            })?;
        route
            .check_pending(&snapshot.state, &mappings)
            .map_err(|_| ineligible())?;
        if !mappings.matches_credential(&route.binding, pin.credential_digest()) {
            return Err(ineligible());
        }
        let command =
            ActivateProviderConnection::from_trusted_validation(connection, validation).map_err(|_| ineligible())?;
        let recheck = self.authorize(caller, request);
        self.management
            .activate_checked(&caller.tenant, command_id, expected, expires_at, command, |state| {
                let scoped = in_scope(state, request);
                async move { scoped && recheck.await.is_ok() }
            })
            .await
            .map_err(failed)
    }
}

impl settings_rpc::Operation for Activations {
    const SERVICE: &'static str = "ProviderActivationService";
    const METHOD: &'static str = ACTIVATION_METHOD;
    const DESCRIPTION: &'static str = "Activates a validated provider connection";
    const TIMEOUT: Duration = Duration::from_secs(30);

    async fn call(&self, caller: &Caller, bytes: &[u8], encoding: ContentType) -> Result<Vec<u8>, ServiceFault> {
        let invalid = || ServiceFault::invalid_argument("invalid activation command");
        let request: Request = encoding.decode(bytes).map_err(|_| invalid())?;
        let (command_id, expected, validation_id) = parse(&request).ok_or_else(invalid)?;
        let connection = ProviderConnectionId::parse(&request.connection_id).map_err(|_| invalid())?;
        let result = self
            .activate(caller, &request, &connection, command_id, expected, &validation_id)
            .await;
        if result.is_ok() {
            self.snapshot(caller, &request, &connection).await?;
        }
        self.authorize(caller, &request).await?;
        encoding
            .encode(&Confirmation {
                parent_node_id: request.parent_node_id,
                connection_id: request.connection_id,
                command_id: request.command_id,
                validation_id: request.validation_id,
                revision: result?.as_u64(),
            })
            .map_err(|_| unavailable())
    }
}

pub(crate) async fn serve(
    client: &async_nats::Client,
    access: PathBuf,
) -> Result<async_nats::service::Service, SettingsError> {
    Policy::load(&access).await?;
    let js = async_nats::jetstream::new(client.clone());
    let receipts = ProviderValidationReceipts::open(&js)
        .await
        .map_err(|_| SettingsError::History)?;
    let inventory = ProviderCustodyInventory::open(&js)
        .await
        .map_err(|_| SettingsError::Inventory)?;
    let management = ProviderConnectionManagement::open(js, STREAM, PREFIX)
        .await
        .map_err(|_| SettingsError::History)?;
    settings_rpc::serve(
        client,
        Activations {
            access,
            management,
            receipts,
            inventory,
        },
    )
    .await
}

#[cfg(test)]
mod tests;
