//! Register a pending connection using deployment-approved catalog and custody metadata.
mod approval;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use grpc_nats_micro::{ContentType, ServiceFault};
use serde::Deserialize;
use trogon_decider_runtime::CommandId;
use trogon_provider_gateway::provider_connection::{
    commands::domain::{CredentialBindingId, ProviderConnectionId},
    credential_release::ModelCredentialBinding,
    custody_inventory::{CustodyInventoryError, ProviderCustodyInventory},
    management::{ProviderConnectionManagement, ProviderConnectionManagementError as Error},
    validator::is_dated_model,
};
use trogonai_proto::google::rpc::Code;
use trogonai_proto::model_access::provider_management::v1alpha1::{
    RegisterConnectionRequest as Request, RegisterConnectionResponse as Confirmation,
};

use self::approval::Approval;
use crate::connection_status::{PREFIX, STREAM, valid_scope};
use crate::model_request::Route;
use crate::settings_rpc::{self, Caller, SettingsError, fault, unavailable};

pub(crate) const METHOD: &str = "RegisterConnection";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    registrations: Vec<Approval>,
}

impl Policy {
    async fn load(path: &Path) -> Result<Self, SettingsError> {
        let policy: Self = settings_rpc::load_policy(path).await?;
        let mut scopes = HashSet::new();
        for row in &policy.registrations {
            row.validate()?;
            if !scopes.insert((&row.tenant, &row.person, &row.connection_id)) {
                return Err(SettingsError::Policy);
            }
        }
        Ok(policy)
    }
}

struct Registrations {
    access: PathBuf,
    inventory: ProviderCustodyInventory,
    management: ProviderConnectionManagement,
}

fn denied() -> ServiceFault {
    fault(Code::PERMISSION_DENIED, "connection registration denied")
}

fn ineligible() -> ServiceFault {
    fault(Code::FAILED_PRECONDITION, "connection cannot be registered")
}

fn failed(error: Error) -> ServiceFault {
    match error {
        Error::Denied => denied(),
        Error::CommandConflict => fault(Code::ABORTED, "registration command changed"),
        Error::AlreadyRegistered => fault(Code::ALREADY_EXISTS, "connection already registered"),
        Error::Register(_) => ineligible(),
        _ => unavailable(),
    }
}

pub(crate) fn parse(request: &Request) -> Option<CommandId> {
    if !valid_scope(&request.parent_node_id, &request.connection_id)
        || !approval::valid_reference(&request.secret_ref)
        || request.served_model.len() > 256
        || !is_dated_model(&request.served_model)
    {
        return None;
    }
    settings_rpc::command_id(&request.command_id)
}

pub(crate) fn matches(request: &Request, confirmation: &Confirmation) -> bool {
    confirmation.command_id == request.command_id
        && confirmation.connection_id == request.connection_id
        && confirmation.parent_node_id == request.parent_node_id
        && confirmation.served_model == request.served_model
        && valid_scope(&request.parent_node_id, &confirmation.binding_id)
        && confirmation.revision > 0
}

impl Registrations {
    async fn authorize(&self, caller: &Caller, request: &Request) -> Result<Approval, ServiceFault> {
        let policy = Policy::load(&self.access).await.map_err(|_| unavailable())?;
        policy
            .registrations
            .into_iter()
            .find(|row| {
                row.tenant == caller.tenant.as_str()
                    && row.person == caller.person.id().as_str()
                    && row.project == request.parent_node_id
                    && row.connection_id == request.connection_id
                    && row.secret_ref == request.secret_ref
                    && row.served_model == request.served_model
            })
            .ok_or_else(denied)
    }
}

impl settings_rpc::Operation for Registrations {
    const SERVICE: &'static str = "ProviderRegistrationService";
    const METHOD: &'static str = METHOD;
    const DESCRIPTION: &'static str = "Registers pending OpenAI Responses connections";
    const TIMEOUT: Duration = Duration::from_secs(30);

    async fn call(&self, caller: &Caller, bytes: &[u8], encoding: ContentType) -> Result<Vec<u8>, ServiceFault> {
        let invalid = || ServiceFault::invalid_argument("invalid registration command");
        let request: Request = encoding.decode(bytes).map_err(|_| invalid())?;
        let command_id = parse(&request).ok_or_else(invalid)?;
        let approval = self.authorize(caller, &request).await?;
        let command = approval.command().map_err(|_| unavailable())?;
        let connection_id = ProviderConnectionId::parse(&approval.connection_id).map_err(|_| unavailable())?;
        let binding_id = CredentialBindingId::parse(&approval.binding_id).map_err(|_| unavailable())?;
        let route = Route {
            tenant: caller.tenant.clone(),
            binding: ModelCredentialBinding::new(caller.tenant.clone(), connection_id.clone(), binding_id),
            connection_id,
            model: approval.served_model.clone(),
        };
        let pending = route.preview_registration(&command).map_err(|_| ineligible())?;
        let mappings = self
            .inventory
            .resolve(&route.binding, &pending)
            .await
            .map_err(|err| match err {
                CustodyInventoryError::Denied => ineligible(),
                _ => unavailable(),
            })?;
        route.check_pending(&pending, &mappings).map_err(|_| ineligible())?;

        // Include the server-owned catalog pin and binding when rechecking the grant.
        let result = self
            .management
            .register_checked(&caller.tenant, command_id, command, async {
                self.authorize(caller, &request)
                    .await
                    .is_ok_and(|current| current == approval)
            })
            .await;
        if self.authorize(caller, &request).await? != approval {
            return Err(denied());
        }
        let revision = result.map_err(failed)?.as_u64();
        encoding
            .encode(&Confirmation {
                parent_node_id: request.parent_node_id,
                connection_id: request.connection_id,
                command_id: request.command_id,
                served_model: request.served_model,
                binding_id: approval.binding_id,
                revision,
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
    let inventory = ProviderCustodyInventory::open(&js)
        .await
        .map_err(|_| SettingsError::Inventory)?;
    let management = ProviderConnectionManagement::open(js, STREAM, PREFIX)
        .await
        .map_err(|_| SettingsError::History)?;
    settings_rpc::serve(
        client,
        Registrations {
            access,
            inventory,
            management,
        },
    )
    .await
}
