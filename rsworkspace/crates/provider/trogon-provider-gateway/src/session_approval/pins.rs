//! Decode one operator-supplied Session approval pin record from stdin JSON.
//!
//! The broker authenticates the publisher. This module checks
//! that the record is exact for that role and tenant, independent of Ready.

mod assignment;
mod constants;

#[cfg(test)]
mod tests;

pub(super) use assignment::{parse_assignment, parse_handoff};

use std::collections::BTreeSet;
use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::VerifyingKey;
use serde::Deserialize;
use serde::de::{Deserializer, Error as _, MapAccess, Visitor};
use trogon_identity_types::SubjectPrincipal;
use trogon_model_access::provider_connection::validation::session::{
    ApprovalRole, EndCommandPins, PrimaryAccessPins, ReadyLaunch, RecoveredExitPins, SourceAccessPins,
    StartCommandPins, TurnAccessPins,
};
use trogon_nats::NatsToken;
use trogon_secrets_client::TenantAccount;
use trogon_session_plan::wire::{agent, plan::ModelDriverRef};
use trogon_session_plan::{ManagedTurnPinParts, ManagedTurnPins};
use trogon_session_store::SessionKey;

use constants::{HEX_LEN, MAX_ID_BYTES, MAX_MESSAGE_TYPE_BYTES, SHA256};

/// One exact owner decision decoded from the operator record.
pub(super) enum Decision {
    Launch(Box<ReadyLaunch>),
    Primary(Box<PrimaryAccessPins>),
    Source(Box<SourceAccessPins>),
    Turn(Box<TurnAccessPins>),
    Start(Box<StartCommandPins>),
    End(Box<EndCommandPins>),
    RecoveredExit(Box<RecoveredExitPins>),
}

/// Parse one JSON record for the authenticated CLI tenant and role.
pub(super) fn parse(
    input: &[u8],
    tenant: &TenantAccount,
    role: ApprovalRole,
) -> Result<Decision, super::SessionApprovalError> {
    if matches!(role, ApprovalRole::ReadOnly) {
        return Err(invalid());
    }
    reject_duplicates(input)?;
    let envelope: Envelope = serde_json::from_slice(input).map_err(|_| invalid())?;
    if envelope.tenant != tenant.as_str() {
        return Err(invalid());
    }
    let key = session_key(&envelope.namespace, &envelope.session_id)?;
    match (role, envelope.decision) {
        (ApprovalRole::Launch, WireDecision::Launch(body)) => {
            Ok(Decision::Launch(Box::new(launch(tenant, key, body)?)))
        }
        (ApprovalRole::Primary, WireDecision::Primary(body)) => {
            Ok(Decision::Primary(Box::new(primary(tenant, key, body)?)))
        }
        (ApprovalRole::Source, WireDecision::Source(body)) => {
            Ok(Decision::Source(Box::new(source(tenant, key, body)?)))
        }
        (ApprovalRole::Turn, WireDecision::Turn(body)) => Ok(Decision::Turn(Box::new(turn(tenant, key, body)?))),
        (ApprovalRole::Scheduler, WireDecision::Start(body)) => {
            Ok(Decision::Start(Box::new(start(tenant, key, body)?)))
        }
        (ApprovalRole::ExitObserver, WireDecision::End(body)) => {
            Ok(Decision::End(Box::new(end_command(tenant, key, body)?)))
        }
        (ApprovalRole::ExitObserver, WireDecision::RecoveredExit(body)) => {
            Ok(Decision::RecoveredExit(Box::new(recovered_exit(tenant, key, body)?)))
        }
        _ => Err(invalid()),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Worker {
    tenant: String,
    namespace: String,
    session_id: String,
    launch: LaunchBody,
    primary: PrimaryBody,
}

pub(super) fn parse_worker(
    input: &[u8],
    tenant: &TenantAccount,
) -> Result<(ReadyLaunch, PrimaryAccessPins), super::SessionApprovalError> {
    reject_duplicates(input)?;
    let worker: Worker = serde_json::from_slice(input).map_err(|_| invalid())?;
    if worker.tenant != tenant.as_str() || worker.launch.attempt != worker.primary.attempt {
        return Err(invalid());
    }
    let key = session_key(&worker.namespace, &worker.session_id)?;
    Ok((
        launch(tenant, key.clone(), worker.launch)?,
        primary(tenant, key, worker.primary)?,
    ))
}

fn invalid() -> super::SessionApprovalError {
    super::SessionApprovalError::InvalidInput
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    tenant: String,
    namespace: String,
    session_id: String,
    decision: WireDecision,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum WireDecision {
    Launch(LaunchBody),
    Primary(PrimaryBody),
    Source(SourceBody),
    Turn(TurnBody),
    Start(CommandBody),
    End(CommandBody),
    RecoveredExit(RecoveredExitBody),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LaunchBody {
    attempt: String,
    execution_subject: String,
    start_digest: String,
    host_artifact_digest: String,
    supervisor_artifact_digest: String,
    product_artifact_digest: String,
    adapter_artifact_digest: String,
    supervisor_key: String,
    confirmation_key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PrimaryBody {
    attempt: String,
    reader: PrincipalBody,
    audience: String,
    plan_digest: String,
    model: String,
    driver: DriverBody,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceBody {
    grant_id: String,
    caller: PrincipalBody,
    plan_digest: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TurnBody {
    caller: PrincipalBody,
    outcome_writer: PrincipalBody,
    plan_digest: String,
    execution_attempt_id: String,
    started_digest: String,
    turn_id: String,
    user_message_id: String,
    assistant_message_id: String,
    prompt_text_digest: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CommandBody {
    attempt: String,
    caller: PrincipalBody,
    original_base64: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecoveredExitBody {
    attempt: String,
    caller: PrincipalBody,
    original_base64: String,
    start_digest: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PrincipalBody {
    kind: String,
    id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DriverBody {
    driver_id: String,
    version: String,
    definition_digest: String,
    translation_contract: ContractBody,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ContractBody {
    message_type: String,
    version: String,
    definition_digest: String,
}

fn launch(
    tenant: &TenantAccount,
    key: SessionKey,
    body: LaunchBody,
) -> Result<ReadyLaunch, super::SessionApprovalError> {
    let attempt = exact_id(&body.attempt)?;
    let execution_subject = exact_subject(&body.execution_subject)?;
    let supervisor_key = verifying_key(&body.supervisor_key)?;
    let confirmation_key = verifying_key(&body.confirmation_key)?;
    if supervisor_key.is_weak() || confirmation_key.is_weak() || supervisor_key == confirmation_key {
        return Err(invalid());
    }
    Ok(ReadyLaunch {
        tenant: tenant.clone(),
        key,
        attempt,
        execution_subject,
        start_digest: digest_hex(&body.start_digest)?,
        host_artifact_digest: digest_hex(&body.host_artifact_digest)?,
        supervisor_artifact_digest: digest_hex(&body.supervisor_artifact_digest)?,
        product_artifact_digest: digest_hex(&body.product_artifact_digest)?,
        adapter_artifact_digest: digest_hex(&body.adapter_artifact_digest)?,
        supervisor_key,
        confirmation_key,
    })
}

fn primary(
    tenant: &TenantAccount,
    key: SessionKey,
    body: PrimaryBody,
) -> Result<PrimaryAccessPins, super::SessionApprovalError> {
    let model = exact_label(&body.model, MAX_ID_BYTES)?;
    Ok(PrimaryAccessPins {
        tenant: tenant.clone(),
        key,
        attempt: exact_id(&body.attempt)?,
        reader: principal(&body.reader)?,
        audience: token(&body.audience)?,
        plan_digest: digest_hex(&body.plan_digest)?,
        model,
        driver: driver(body.driver)?,
    })
}

fn source(
    tenant: &TenantAccount,
    key: SessionKey,
    body: SourceBody,
) -> Result<SourceAccessPins, super::SessionApprovalError> {
    Ok(SourceAccessPins {
        tenant: tenant.clone(),
        key,
        grant_id: token(&body.grant_id)?,
        caller: principal(&body.caller)?,
        plan_digest: digest_hex(&body.plan_digest)?,
    })
}

fn turn(
    tenant: &TenantAccount,
    key: SessionKey,
    body: TurnBody,
) -> Result<TurnAccessPins, super::SessionApprovalError> {
    let pins = ManagedTurnPins::new(ManagedTurnPinParts {
        caller: principal(&body.caller)?,
        outcome_writer: principal(&body.outcome_writer)?,
        key,
        plan_digest: digest_hex(&body.plan_digest)?,
        execution_attempt_id: exact_id(&body.execution_attempt_id)?,
        started_digest: digest_hex(&body.started_digest)?,
        turn_id: exact_id(&body.turn_id)?,
        user_message_id: exact_id(&body.user_message_id)?,
        assistant_message_id: exact_id(&body.assistant_message_id)?,
        prompt_text_digest: digest_hex(&body.prompt_text_digest)?,
    })
    .map_err(|_| invalid())?;
    Ok(TurnAccessPins {
        tenant: tenant.clone(),
        pins,
    })
}

fn start(
    tenant: &TenantAccount,
    key: SessionKey,
    body: CommandBody,
) -> Result<StartCommandPins, super::SessionApprovalError> {
    Ok(StartCommandPins {
        tenant: tenant.clone(),
        key,
        attempt: exact_id(&body.attempt)?,
        caller: principal(&body.caller)?,
        original: original_bytes(&body.original_base64)?,
    })
}

fn end_command(
    tenant: &TenantAccount,
    key: SessionKey,
    body: CommandBody,
) -> Result<EndCommandPins, super::SessionApprovalError> {
    Ok(EndCommandPins {
        tenant: tenant.clone(),
        key,
        attempt: exact_id(&body.attempt)?,
        caller: principal(&body.caller)?,
        original: original_bytes(&body.original_base64)?,
    })
}

fn recovered_exit(
    tenant: &TenantAccount,
    key: SessionKey,
    body: RecoveredExitBody,
) -> Result<RecoveredExitPins, super::SessionApprovalError> {
    Ok(RecoveredExitPins {
        end: EndCommandPins {
            tenant: tenant.clone(),
            key,
            attempt: exact_id(&body.attempt)?,
            caller: principal(&body.caller)?,
            original: original_bytes(&body.original_base64)?,
        },
        start_digest: digest_hex(&body.start_digest)?,
    })
}

fn driver(body: DriverBody) -> Result<ModelDriverRef, super::SessionApprovalError> {
    let driver_id = exact_label(&body.driver_id, MAX_ID_BYTES)?;
    let version = exact_label(&body.version, MAX_ID_BYTES)?;
    let message_type = exact_label(&body.translation_contract.message_type, MAX_MESSAGE_TYPE_BYTES)?;
    let contract_version = exact_label(&body.translation_contract.version, MAX_ID_BYTES)?;
    Ok(ModelDriverRef {
        driver_id: Some(driver_id),
        version: Some(version),
        definition_digest: agent_digest(&body.definition_digest)?.into(),
        translation_contract: agent::ConfigurationContractRef {
            message_type,
            version: contract_version,
            definition_digest: agent_digest(&body.translation_contract.definition_digest)?.into(),
        }
        .into(),
    })
}

fn agent_digest(value: &str) -> Result<agent::Digest, super::SessionApprovalError> {
    Ok(agent::Digest {
        algorithm: SHA256.into(),
        value: digest_hex(value)?.to_vec(),
    })
}

fn principal(body: &PrincipalBody) -> Result<SubjectPrincipal, super::SessionApprovalError> {
    SubjectPrincipal::from_tokens(&body.kind, &body.id).map_err(|_| invalid())
}

fn session_key(namespace: &str, session_id: &str) -> Result<SessionKey, super::SessionApprovalError> {
    SessionKey::new(token(namespace)?, session_id).map_err(|_| invalid())
}

fn token(value: &str) -> Result<NatsToken, super::SessionApprovalError> {
    NatsToken::new(value).map_err(|_| invalid())
}

fn original_bytes(value: &str) -> Result<Vec<u8>, super::SessionApprovalError> {
    let bytes = STANDARD.decode(value.as_bytes()).map_err(|_| invalid())?;
    if bytes.is_empty() || bytes.len() > trogon_session_store::MAX_SESSION_FACT_PLAINTEXT_BYTES {
        return Err(invalid());
    }
    Ok(bytes)
}

fn verifying_key(value: &str) -> Result<VerifyingKey, super::SessionApprovalError> {
    VerifyingKey::from_bytes(&digest_hex(value)?).map_err(|_| invalid())
}

fn digest_hex(value: &str) -> Result<[u8; 32], super::SessionApprovalError> {
    if value.len() != HEX_LEN || !value.bytes().all(is_lower_hex) {
        return Err(invalid());
    }
    let mut out = [0u8; 32];
    hex::decode_to_slice(value, &mut out).map_err(|_| invalid())?;
    Ok(out)
}

fn is_lower_hex(byte: u8) -> bool {
    byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)
}

fn exact_id(value: &str) -> Result<String, super::SessionApprovalError> {
    if value.is_empty()
        || value.len() > MAX_ID_BYTES
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        return Err(invalid());
    }
    Ok(value.to_owned())
}

fn exact_label(value: &str, max_bytes: usize) -> Result<String, super::SessionApprovalError> {
    if value.is_empty() || value.len() > max_bytes || value.chars().any(ambiguous_char) {
        return Err(invalid());
    }
    Ok(value.to_owned())
}

fn exact_subject(value: &str) -> Result<String, super::SessionApprovalError> {
    if value.is_empty() || value.chars().any(ambiguous_char) {
        return Err(invalid());
    }
    Ok(value.to_owned())
}

fn ambiguous_char(ch: char) -> bool {
    ch == '*' || ch == '>' || ch.is_whitespace() || ch.is_control()
}

fn reject_duplicates(input: &[u8]) -> Result<(), super::SessionApprovalError> {
    serde_json::from_slice::<DuplicateFree>(input)
        .map(|_| ())
        .map_err(|_| invalid())
}

struct DuplicateFree;

impl<'de> Deserialize<'de> for DuplicateFree {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(DuplicateFreeVisitor)
    }
}

struct DuplicateFreeVisitor;

impl<'de> Visitor<'de> for DuplicateFreeVisitor {
    type Value = DuplicateFree;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("JSON without duplicate object keys")
    }

    // Serde structs also accept positional arrays. Owner records must use
    // named fields, with only strings for leaf values.
    fn visit_str<E>(self, _: &str) -> Result<DuplicateFree, E> {
        Ok(DuplicateFree)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<DuplicateFree, A::Error> {
        let mut seen = BTreeSet::new();
        while let Some(key) = map.next_key::<String>()? {
            map.next_value::<DuplicateFree>()?;
            if !seen.insert(key) {
                return Err(A::Error::custom("duplicate object key"));
            }
        }
        Ok(DuplicateFree)
    }
}
