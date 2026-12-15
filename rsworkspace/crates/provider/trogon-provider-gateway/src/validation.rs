//! Independently authorized, version-pinned validation for signed-in Provider Settings.
pub(crate) mod commands;

use std::path::{Path, PathBuf};
use std::time::Duration;

use grpc_nats_micro::{ContentType, ServiceFault};
use serde::Deserialize;
use trogon_credential_domain::RuntimeServiceId;
use trogon_decider_runtime::{CommandId, StreamPosition};
use trogon_provider_gateway::provider_connection::{
    credential_release::ModelCredentialValidation,
    custody_inventory::{CustodyInventoryError, ProviderCustodyInventory},
    management::ProviderConnectionManagement,
    validation::{ProviderValidationReceiptError, ProviderValidationReceipts},
    validator::{OpenAiResponsesValidator, OpenAiValidationError},
};
use trogon_secrets_client::{ReleaseClient, ReleaseClientConfig, RuntimeService, ServiceXkey};
use trogon_std::time::SystemClock;
use trogonai_proto::google::rpc::Code;
use trogonai_proto::model_access::provider_management::v1alpha1::{
    ValidateConnectionRequest as Request, ValidateConnectionResponse as Confirmation,
};

use crate::connection_approval::Approval;
use crate::connection_status::{PREFIX, STREAM, valid_scope};
use crate::settings_rpc::{self, Caller, SettingsError, fault, unavailable};
use commands::Commands;

pub(crate) const METHOD: &str = "ValidateConnection";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    workload: Workload,
    validations: Vec<Approval>,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Workload {
    validator_runtime: String,
    model_runtime: String,
    secrets_service_xkey: String,
}

impl Workload {
    fn config(&self) -> Result<(ReleaseClientConfig, RuntimeService), SettingsError> {
        let runtime = |name: &str| {
            let id = RuntimeServiceId::new(name).map_err(|_| SettingsError::Policy)?;
            RuntimeService::new(&id).map_err(|_| SettingsError::Policy)
        };
        let validator = runtime(&self.validator_runtime)?;
        let model = runtime(&self.model_runtime)?;
        if validator == model {
            return Err(SettingsError::Policy);
        }
        let key = ServiceXkey::from_public_key(&self.secrets_service_xkey).map_err(|_| SettingsError::Policy)?;
        Ok((ReleaseClientConfig::new(validator, key), model))
    }
}

impl Policy {
    async fn load(path: &Path) -> Result<Self, SettingsError> {
        let policy: Self = settings_rpc::load_policy(path).await?;
        Approval::validate_all(&policy.validations)?;
        Ok(policy)
    }
}

struct Validations {
    client: async_nats::Client,
    access: PathBuf,
    workload: Workload,
    inventory: ProviderCustodyInventory,
    management: ProviderConnectionManagement,
    receipts: ProviderValidationReceipts,
    commands: Commands,
}

fn denied() -> ServiceFault {
    fault(Code::PERMISSION_DENIED, "connection validation denied")
}

fn conflict() -> ServiceFault {
    fault(Code::ABORTED, "refresh connection status")
}

fn ineligible() -> ServiceFault {
    fault(Code::FAILED_PRECONDITION, "connection validation failed")
}

pub(crate) fn parse(request: &Request) -> Option<(CommandId, StreamPosition)> {
    if !valid_scope(&request.parent_node_id, &request.connection_id) {
        return None;
    }
    Some((
        settings_rpc::command_id(&request.command_id)?,
        StreamPosition::try_new(request.expected_revision).ok()?,
    ))
}

pub(crate) fn matches(request: &Request, confirmation: &Confirmation) -> bool {
    confirmation.parent_node_id == request.parent_node_id
        && confirmation.connection_id == request.connection_id
        && confirmation.command_id == request.command_id
        && confirmation.revision == request.expected_revision
        && confirmation.validation_id.len() == 64
        && confirmation
            .validation_id
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

impl Validations {
    async fn authorize(&self, caller: &Caller, request: &Request) -> Result<Approval, ServiceFault> {
        let policy = Policy::load(&self.access).await.map_err(|_| unavailable())?;
        if policy.workload != self.workload {
            return Err(denied());
        }
        policy
            .validations
            .into_iter()
            .find(|row| {
                row.tenant == caller.tenant.as_str()
                    && row.person == caller.person.id().as_str()
                    && row.project == request.parent_node_id
                    && row.connection_id == request.connection_id
            })
            .ok_or_else(denied)
    }

    async fn validate(
        &self,
        caller: &Caller,
        request: &Request,
        id: CommandId,
        expected: StreamPosition,
        approval: &Approval,
    ) -> Result<String, ServiceFault> {
        let route = approval.route(&caller.tenant).map_err(|_| unavailable())?;
        let snapshot = self
            .management
            .read(&caller.tenant, &route.connection_id)
            .await
            .map_err(|_| unavailable())?;
        if snapshot.revision != Some(expected) {
            return Err(conflict());
        }
        let command = approval.command().map_err(|_| unavailable())?;
        if snapshot.state != route.preview_registration(&command).map_err(|_| ineligible())? {
            return Err(denied());
        }
        let mappings = self
            .inventory
            .resolve(&route.binding, &snapshot.state)
            .await
            .map_err(|err| match err {
                CustodyInventoryError::Denied => ineligible(),
                _ => unavailable(),
            })?;
        route
            .check_pending(&snapshot.state, &mappings)
            .map_err(|_| ineligible())?;
        if self.authorize(caller, request).await? != *approval {
            return Err(denied());
        }
        let digest = mappings.credential_digest(&route.binding).ok_or_else(ineligible)?;
        let candidate = self
            .commands
            .once(caller, id, request, async |claim| {
                let (config, model) = self.workload.config().map_err(|_| unavailable())?;
                let release = ReleaseClient::new(self.client.clone(), SystemClock, config);
                let credentials =
                    ModelCredentialValidation::new(mappings, release, &model).map_err(|_| ineligible())?;
                let validator = OpenAiResponsesValidator::new(
                    self.management.clone(),
                    self.receipts.clone(),
                    credentials,
                    approval.approved_model().map_err(|_| unavailable())?,
                );
                validator
                    .validate_linked(
                        &route.binding,
                        id,
                        |revision| async move {
                            revision == expected
                                && self
                                    .authorize(caller, request)
                                    .await
                                    .is_ok_and(|current| current == *approval)
                        },
                        |receipt| async move { claim.link(receipt).await.is_ok() },
                    )
                    .await
                    .map_err(|error| match error {
                        OpenAiValidationError::Denied => denied(),
                        OpenAiValidationError::ConnectionChanged => conflict(),
                        OpenAiValidationError::Management(_)
                        | OpenAiValidationError::Receipts(_)
                        | OpenAiValidationError::Timeout
                        | OpenAiValidationError::Publish(_)
                        | OpenAiValidationError::UnconfirmedPublish => unavailable(),
                        _ => ineligible(),
                    })
            })
            .await?;
        let receipt = candidate.id;
        let verified = self
            .receipts
            .verify(&caller.tenant, &snapshot.state, expected, &receipt)
            .await
            .map_err(|err| match err {
                ProviderValidationReceiptError::NotFound if candidate.publishing => unavailable(),
                ProviderValidationReceiptError::Read(_) | ProviderValidationReceiptError::Inspect(_) => unavailable(),
                _ => ineligible(),
            })?;
        if verified.command_id().is_some_and(|command| command != id)
            || (candidate.publishing && verified.command_id().is_none())
        {
            return Err(ineligible());
        }
        if verified.credential_pin().map(|pin| pin.credential_digest()) != Some(&digest) {
            return Err(ineligible());
        }
        if self
            .management
            .read(&caller.tenant, &route.connection_id)
            .await
            .map_err(|_| unavailable())?
            != snapshot
        {
            return Err(conflict());
        }
        Ok(receipt.as_str().to_owned())
    }
}

impl settings_rpc::Operation for Validations {
    const SERVICE: &'static str = "ProviderValidationService";
    const METHOD: &'static str = METHOD;
    const DESCRIPTION: &'static str = "Validates a pending OpenAI Responses connection";
    const TIMEOUT: Duration = Duration::from_secs(30);

    async fn call(&self, caller: &Caller, bytes: &[u8], encoding: ContentType) -> Result<Vec<u8>, ServiceFault> {
        let invalid = || ServiceFault::invalid_argument("invalid validation command");
        let request: Request = encoding.decode(bytes).map_err(|_| invalid())?;
        let (id, expected) = parse(&request).ok_or_else(invalid)?;
        let approval = self.authorize(caller, &request).await?;
        let result = self.validate(caller, &request, id, expected, &approval).await;
        if self.authorize(caller, &request).await? != approval {
            return Err(denied());
        }
        encoding
            .encode(&Confirmation {
                parent_node_id: request.parent_node_id,
                connection_id: request.connection_id,
                command_id: request.command_id,
                revision: expected.as_u64(),
                validation_id: result?,
            })
            .map_err(|_| unavailable())
    }
}

pub(crate) async fn serve(
    client: &async_nats::Client,
    access: PathBuf,
) -> Result<async_nats::service::Service, SettingsError> {
    let workload = Policy::load(&access).await?.workload;
    workload.config()?;
    let js = async_nats::jetstream::new(client.clone());
    let commands = Commands::open(&js).await?;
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
        Validations {
            client: client.clone(),
            access,
            workload,
            inventory,
            management,
            receipts,
            commands,
        },
    )
    .await
}
