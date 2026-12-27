//! Protobuf requests and replies, and the service call each one names.
//!
//! The generated request types derive `Debug` and hold secret values as plain
//! strings, so this module moves each value into [`Plaintext`] the moment a
//! request is decoded and never formats a request.

use buffa::Message as _;
use trogon_decider_runtime::CommandPrincipal;
use trogonai_proto::agent_vault::service_v1alpha1 as proto;
use trogonai_proto::agent_vault::{AgentVaultQueryCase, AgentVaultQueryReplyCase, AgentVaultRequestCase};

use crate::error::ServiceError;
use crate::plaintext::{CaptureHandle, Plaintext};
use crate::request::{AddContact, AddEnvironmentSecret, AddLogin, AddPaymentCard, ChargeAmount};
use crate::service::{AgentVaultService, UseScope};
use crate::store::VaultStore;

fn undecodable(message: &'static str, error: impl std::fmt::Display) -> ServiceError {
    ServiceError::InvalidRequest(format!("payload is not a {message}: {error}"))
}

fn blank_to_none(text: String) -> Option<String> {
    (!text.trim().is_empty()).then_some(text)
}

/// Decodes and runs one command, answering with the ids it produced.
pub async fn execute<S: VaultStore>(
    service: &AgentVaultService<S>,
    caller: &CommandPrincipal,
    payload: &[u8],
) -> Result<proto::AgentVaultAccepted, ServiceError> {
    let request = proto::AgentVaultRequest::decode_from_slice(payload)
        .map_err(|error| undecodable("AgentVaultRequest", error))?;
    let command = request
        .command
        .ok_or_else(|| ServiceError::InvalidRequest("AgentVaultRequest carries no command".into()))?;
    let mut accepted = proto::AgentVaultAccepted::default();
    match command {
        AgentVaultRequestCase::OpenVault(request) => {
            let vault_id = service.open_vault(caller, &request.project_id).await?;
            accepted.vault_id = Some(vault_id.to_string());
        }
        AgentVaultRequestCase::AddLogin(request) => {
            let request = *request;
            let vault_id = request.vault_id.clone();
            let item_id = service
                .add_login(
                    caller,
                    AddLogin {
                        vault_id: request.vault_id,
                        username: request.username,
                        password: Plaintext::new(request.password),
                        websites: request.websites,
                        display_label: request.display_label,
                        usage_hint: request.usage_hint,
                    },
                )
                .await?;
            accepted.vault_id = Some(vault_id);
            accepted.item_id = Some(item_id.to_string());
        }
        AgentVaultRequestCase::AddPaymentCard(request) => {
            let request = *request;
            let capture_handle = CaptureHandle::parse(request.capture_handle)
                .ok_or_else(|| ServiceError::InvalidRequest("capture_handle is empty".into()))?;
            let vault_id = request.vault_id.clone();
            let item_id = service
                .add_payment_card(
                    caller,
                    AddPaymentCard {
                        vault_id: request.vault_id,
                        capture_handle,
                        nickname: blank_to_none(request.nickname),
                        cardholder_name: blank_to_none(request.cardholder_name),
                        billing_address: request.billing_address,
                        usage_hint: request.usage_hint,
                    },
                )
                .await?;
            accepted.vault_id = Some(vault_id);
            accepted.item_id = Some(item_id.to_string());
        }
        AgentVaultRequestCase::ReplacePaymentCard(request) => {
            let request = *request;
            let capture_handle = CaptureHandle::parse(request.capture_handle)
                .ok_or_else(|| ServiceError::InvalidRequest("capture_handle is empty".into()))?;
            service
                .replace_payment_card(caller, &request.vault_id, &request.item_id, &capture_handle)
                .await?;
            accepted.vault_id = Some(request.vault_id);
            accepted.item_id = Some(request.item_id);
        }
        AgentVaultRequestCase::AddContact(request) => {
            let request = *request;
            let fields = request.fields.into_option().unwrap_or_default();
            let vault_id = request.vault_id.clone();
            let item_id = service
                .add_contact(
                    caller,
                    AddContact {
                        vault_id: request.vault_id,
                        display_label: blank_to_none(request.display_label),
                        full_name: fields.full_name,
                        email: fields.email,
                        phone: fields.phone,
                        address: crate::address::from_wire(fields.postal_address.as_option())
                            .map_err(|error| ServiceError::InvalidRequest(error.to_string()))?,
                        usage_hint: request.usage_hint,
                    },
                )
                .await?;
            accepted.vault_id = Some(vault_id);
            accepted.item_id = Some(item_id.to_string());
        }
        AgentVaultRequestCase::AddEnvironmentSecret(request) => {
            let request = *request;
            let vault_id = request.vault_id.clone();
            let item_id = service
                .add_environment_secret(
                    caller,
                    AddEnvironmentSecret {
                        vault_id: request.vault_id,
                        variable_name: request.variable_name,
                        value: Plaintext::new(request.value),
                        label: request.label,
                        usage_hint: request.usage_hint,
                    },
                )
                .await?;
            accepted.vault_id = Some(vault_id);
            accepted.item_id = Some(item_id.to_string());
        }
        AgentVaultRequestCase::ReplaceSecret(request) => {
            let request = *request;
            let value = Plaintext::new(request.value);
            service
                .replace_secret(caller, &request.vault_id, &request.item_id, &value)
                .await?;
            accepted.vault_id = Some(request.vault_id);
            accepted.item_id = Some(request.item_id);
        }
        AgentVaultRequestCase::ReviseHint(request) => {
            service
                .revise_hint(
                    caller,
                    &request.vault_id,
                    &request.item_id,
                    blank_to_none(request.usage_hint.clone()),
                )
                .await?;
            accepted.vault_id = Some(request.vault_id);
            accepted.item_id = Some(request.item_id);
        }
        AgentVaultRequestCase::DisableItem(request) => {
            service
                .disable_item(caller, &request.vault_id, &request.item_id)
                .await?;
            accepted.vault_id = Some(request.vault_id);
            accepted.item_id = Some(request.item_id);
        }
        AgentVaultRequestCase::EnableItem(request) => {
            service.enable_item(caller, &request.vault_id, &request.item_id).await?;
            accepted.vault_id = Some(request.vault_id);
            accepted.item_id = Some(request.item_id);
        }
        AgentVaultRequestCase::DestroyItem(request) => {
            service
                .destroy_item(caller, &request.vault_id, &request.item_id)
                .await?;
            accepted.vault_id = Some(request.vault_id);
            accepted.item_id = Some(request.item_id);
        }
        AgentVaultRequestCase::GrantUse(request) => {
            let grant_id = service
                .grant_use(caller, &request.vault_id, &request.item_id, &request.agent_id)
                .await?;
            accepted.vault_id = Some(request.vault_id);
            accepted.item_id = Some(request.item_id);
            accepted.grant_id = Some(grant_id.to_string());
        }
        AgentVaultRequestCase::RevokeGrant(request) => {
            service
                .revoke_grant(caller, &request.vault_id, &request.grant_id)
                .await?;
            accepted.vault_id = Some(request.vault_id);
            accepted.grant_id = Some(request.grant_id);
        }
        AgentVaultRequestCase::CloseVault(request) => {
            service.close_vault(caller, &request.vault_id).await?;
            accepted.vault_id = Some(request.vault_id);
        }
        AgentVaultRequestCase::RequestUse(request) => {
            let amount = match (request.amount_minor, request.currency.clone()) {
                (Some(amount_minor), Some(currency)) => Some(ChargeAmount { amount_minor, currency }),
                (None, None) => None,
                _ => {
                    return Err(ServiceError::InvalidRequest(
                        "amount_minor and currency go together".into(),
                    ));
                }
            };
            let attempt_id = service
                .request_use_on(
                    caller,
                    &request.vault_id,
                    &request.item_id,
                    &request.session_id,
                    amount,
                    UseScope {
                        origin: request.origin.as_deref().filter(|origin| !origin.is_empty()),
                        submit: request.submit.unwrap_or(false),
                    },
                )
                .await?;
            accepted.vault_id = Some(request.vault_id);
            accepted.item_id = Some(request.item_id);
            accepted.attempt_id = Some(attempt_id.to_string());
        }
    }
    Ok(accepted)
}

/// Decodes and answers one query.
pub async fn query<S: VaultStore>(
    service: &AgentVaultService<S>,
    caller: &CommandPrincipal,
    payload: &[u8],
) -> Result<proto::AgentVaultQueryReply, ServiceError> {
    let request =
        proto::AgentVaultQuery::decode_from_slice(payload).map_err(|error| undecodable("AgentVaultQuery", error))?;
    let query = request
        .query
        .ok_or_else(|| ServiceError::InvalidRequest("AgentVaultQuery carries no query".into()))?;
    let reply = match query {
        AgentVaultQueryCase::VaultSummary(request) => {
            AgentVaultQueryReplyCase::from(service.vault_summary(caller, &request.vault_id).await?)
        }
        AgentVaultQueryCase::ListItems(request) => AgentVaultQueryReplyCase::from(
            service
                .list_items(
                    caller,
                    &request.vault_id,
                    request.kind.as_deref().unwrap_or(""),
                    request.search.as_deref().unwrap_or(""),
                )
                .await?,
        ),
        AgentVaultQueryCase::GetItem(request) => {
            AgentVaultQueryReplyCase::from(service.get_item(caller, &request.vault_id, &request.item_id).await?)
        }
        AgentVaultQueryCase::ListGrants(request) => AgentVaultQueryReplyCase::from(
            service
                .list_grants(caller, &request.vault_id, request.item_id.as_deref().unwrap_or(""))
                .await?,
        ),
        AgentVaultQueryCase::GetAttempt(request) => {
            AgentVaultQueryReplyCase::from(service.get_attempt(caller, &request.attempt_id).await?)
        }
        AgentVaultQueryCase::MyVault(request) => {
            AgentVaultQueryReplyCase::from(service.my_vault(caller, &request.project_id).await?)
        }
        AgentVaultQueryCase::ListAttempts(request) => AgentVaultQueryReplyCase::from(
            service
                .list_attempts(
                    caller,
                    &request.vault_id,
                    request.item_id.as_deref().unwrap_or(""),
                    request.status.as_deref().unwrap_or(""),
                )
                .await?,
        ),
        AgentVaultQueryCase::ListVaultHistory(request) => AgentVaultQueryReplyCase::from(
            service
                .list_vault_history(
                    caller,
                    &request.vault_id,
                    request.page_size.unwrap_or(0),
                    request.page_token.as_deref().unwrap_or(""),
                )
                .await?,
        ),
    };
    Ok(proto::AgentVaultQueryReply { reply: Some(reply) })
}
