//! Exact, domain-separated digests for one Ready launch, one primary model
//! approval, one session-source grant, one managed-turn grant and one
//! scheduler or exit-observer command. Owners hash these pins into protected
//! attempt history; the digests never carry secrets, JSON or runtime lease
//! state.

use std::sync::OnceLock;

use buffa::{Message, MessageName};
use sha2::{Digest as _, Sha256};
use trogon_proto_preflight::{WireLimits, WireSchemaPool, preflight};
use trogon_session_plan::ManagedTurnPins;
use trogon_session_store::wire;

use super::super::{
    ApprovedPrimaryAccess, ModelDriverRef, NatsToken, ReadyLaunch, SessionKey, SubjectPrincipal, TenantAccount,
};
use crate::provider_connection::validation::session::GrantError;

use super::constants::{
    END_COMMAND_DOMAIN, END_PHASE, LAUNCH_DOMAIN, PRIMARY_DOMAIN, RECOVERED_EXIT_DOMAIN, SOURCE_DOMAIN,
    START_COMMAND_DOMAIN, START_PHASE, TURN_DOMAIN,
};

/// Stable primary-approval pins without the live watch or deadline.
#[derive(Clone)]
pub struct PrimaryAccessPins {
    pub tenant: TenantAccount,
    pub key: SessionKey,
    pub attempt: String,
    pub reader: SubjectPrincipal,
    pub audience: NatsToken,
    pub plan_digest: [u8; 32],
    pub model: String,
    pub driver: ModelDriverRef,
}

impl From<&ApprovedPrimaryAccess> for PrimaryAccessPins {
    fn from(access: &ApprovedPrimaryAccess) -> Self {
        Self {
            tenant: access.tenant.clone(),
            key: access.key.clone(),
            attempt: access.attempt.clone(),
            reader: access.reader.clone(),
            audience: access.audience.clone(),
            plan_digest: access.plan_digest,
            model: access.model.clone(),
            driver: access.driver.clone(),
        }
    }
}

/// Session-source approval pins without an attempt. Recovery spans attempt
/// boundaries, so one immutable decision binds grant id and Session only.
#[derive(Clone)]
pub struct SourceAccessPins {
    pub tenant: TenantAccount,
    pub key: SessionKey,
    pub grant_id: NatsToken,
    pub caller: SubjectPrincipal,
    pub plan_digest: [u8; 32],
}

/// Managed-turn approval pins for one exact Session turn. Distinct from source,
/// primary and launch; the subject coordinate is the turn id alone.
#[derive(Clone)]
pub struct TurnAccessPins {
    pub tenant: TenantAccount,
    pub pins: ManagedTurnPins,
}

/// Exact StartExecutionAttempt bytes bound to one scheduler identity.
#[derive(Clone)]
pub struct StartCommandPins {
    pub tenant: TenantAccount,
    pub key: SessionKey,
    pub attempt: String,
    pub caller: SubjectPrincipal,
    pub original: Vec<u8>,
}

/// Exact EndExecutionAttempt bytes bound to one exit-observer identity.
#[derive(Clone)]
pub struct EndCommandPins {
    pub tenant: TenantAccount,
    pub key: SessionKey,
    pub attempt: String,
    pub caller: SubjectPrincipal,
    pub original: Vec<u8>,
}

/// Exit-observer retirement after supervisor loss. Reuses the attempt's
/// exit-observer subject so ordinary end and recovered exit cannot both grant.
#[derive(Clone)]
pub struct RecoveredExitPins {
    pub end: EndCommandPins,
    pub start_digest: [u8; 32],
}

fn put_str(digest: &mut Sha256, field: &str) {
    digest.update((field.len() as u64).to_be_bytes());
    digest.update(field.as_bytes());
}

fn put_bytes(digest: &mut Sha256, field: &[u8]) {
    digest.update((field.len() as u64).to_be_bytes());
    digest.update(field);
}

fn put_session_key(digest: &mut Sha256, tenant: &TenantAccount, key: &SessionKey) {
    put_str(digest, tenant.as_str());
    put_str(digest, key.namespace().as_str());
    put_str(digest, key.session_id());
}

fn put_session(digest: &mut Sha256, tenant: &TenantAccount, key: &SessionKey, attempt: &str) {
    put_session_key(digest, tenant, key);
    put_str(digest, attempt);
}

fn require_driver(driver: &ModelDriverRef) -> Result<(), GrantError> {
    let id = driver
        .driver_id
        .as_deref()
        .filter(|value| !value.is_empty())
        .ok_or(GrantError::Denied)?;
    let version = driver
        .version
        .as_deref()
        .filter(|value| !value.is_empty())
        .ok_or(GrantError::Denied)?;
    if id.len() > 128 || version.len() > 128 {
        return Err(GrantError::Denied);
    }
    let definition = driver.definition_digest.as_option().ok_or(GrantError::Denied)?;
    if definition.algorithm != "sha256" || definition.value.len() != 32 {
        return Err(GrantError::Denied);
    }
    let contract = driver.translation_contract.as_option().ok_or(GrantError::Denied)?;
    if contract.message_type.is_empty()
        || contract.message_type.len() > 512
        || contract.version.is_empty()
        || contract.version.len() > 128
    {
        return Err(GrantError::Denied);
    }
    let contract_digest = contract.definition_digest.as_option().ok_or(GrantError::Denied)?;
    if contract_digest.algorithm != "sha256" || contract_digest.value.len() != 32 {
        return Err(GrantError::Denied);
    }
    Ok(())
}

/// Digest of every Ready launch measurement and both public keys.
pub(super) fn launch_digest(launch: &ReadyLaunch) -> Result<[u8; 32], GrantError> {
    if launch.supervisor_key.is_weak()
        || launch.confirmation_key.is_weak()
        || launch.supervisor_key == launch.confirmation_key
        || launch.execution_subject.trim().is_empty()
        || launch.attempt.is_empty()
    {
        return Err(GrantError::Denied);
    }
    let mut digest = Sha256::new();
    digest.update(LAUNCH_DOMAIN);
    put_session(&mut digest, &launch.tenant, &launch.key, &launch.attempt);
    put_str(&mut digest, &launch.execution_subject);
    for field in [
        &launch.start_digest,
        &launch.host_artifact_digest,
        &launch.supervisor_artifact_digest,
        &launch.product_artifact_digest,
        &launch.adapter_artifact_digest,
        launch.supervisor_key.as_bytes(),
        launch.confirmation_key.as_bytes(),
    ] {
        digest.update(field);
    }
    Ok(digest.finalize().into())
}

/// Digest of the exact primary model approval pins for one attempt.
pub(super) fn primary_digest(access: &PrimaryAccessPins) -> Result<[u8; 32], GrantError> {
    if access.attempt.is_empty() || access.model.is_empty() {
        return Err(GrantError::Denied);
    }
    require_driver(&access.driver)?;
    let mut digest = Sha256::new();
    digest.update(PRIMARY_DOMAIN);
    put_session(&mut digest, &access.tenant, &access.key, &access.attempt);
    put_str(&mut digest, &access.reader.to_string());
    put_str(&mut digest, access.audience.as_str());
    digest.update(access.plan_digest);
    put_str(&mut digest, &access.model);
    put_bytes(&mut digest, &access.driver.encode_to_vec());
    Ok(digest.finalize().into())
}

/// Digest of one session-source grant for an exact caller and plan.
pub(super) fn source_digest(pins: &SourceAccessPins) -> Result<[u8; 32], GrantError> {
    let mut digest = Sha256::new();
    digest.update(SOURCE_DOMAIN);
    put_session_key(&mut digest, &pins.tenant, &pins.key);
    put_str(&mut digest, pins.grant_id.as_str());
    put_str(&mut digest, &pins.caller.to_string());
    digest.update(pins.plan_digest);
    Ok(digest.finalize().into())
}

/// Digest of one managed-turn grant. Binds tenant and every ManagedTurnPins
/// field under a distinct domain with length-framed variable fields.
pub(super) fn turn_digest(pins: &TurnAccessPins) -> Result<[u8; 32], GrantError> {
    let turn = &pins.pins;
    if turn.turn_id().is_empty()
        || turn.execution_attempt_id().is_empty()
        || turn.user_message_id().is_empty()
        || turn.assistant_message_id().is_empty()
    {
        return Err(GrantError::Denied);
    }
    let mut digest = Sha256::new();
    digest.update(TURN_DOMAIN);
    put_session_key(&mut digest, &pins.tenant, turn.key());
    put_str(&mut digest, &turn.caller().to_string());
    put_str(&mut digest, &turn.outcome_writer().to_string());
    put_bytes(&mut digest, turn.plan_digest());
    put_str(&mut digest, turn.execution_attempt_id());
    put_bytes(&mut digest, turn.started_digest());
    put_str(&mut digest, turn.turn_id());
    put_str(&mut digest, turn.user_message_id());
    put_str(&mut digest, turn.assistant_message_id());
    put_bytes(&mut digest, turn.prompt_text_digest());
    Ok(digest.finalize().into())
}

// Match Session storage's wire limits before a one-use approval is consumed.
// A normal protobuf decoder can discard fields or merge repeated values.
fn decode_command<M: Message + MessageName>(original: &[u8]) -> Result<M, GrantError> {
    static SCHEMA: OnceLock<Option<WireSchemaPool>> = OnceLock::new();
    let descriptor = SCHEMA
        .get_or_init(|| {
            WireSchemaPool::from_descriptor_set_json(trogonai_proto::session_contracts::FILE_DESCRIPTOR_SET_JSON).ok()
        })
        .as_ref()
        .and_then(|schema| schema.message_by_name(M::FULL_NAME))
        .ok_or(GrantError::Unavailable)?;
    let limits = WireLimits::new(131072, 24, 4096).map_err(|_| GrantError::Unavailable)?;
    preflight(&descriptor, original, limits).map_err(|_| GrantError::Denied)?;
    M::decode_from_slice(original).map_err(|_| GrantError::Denied)
}

fn require_command_identity(
    key: &SessionKey,
    attempt: &str,
    session_id: &str,
    command_attempt: &str,
) -> Result<(), GrantError> {
    if attempt.is_empty()
        || attempt.len() > 128
        || !attempt
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        || session_id != key.session_id()
        || command_attempt != attempt
    {
        return Err(GrantError::Denied);
    }
    Ok(())
}

fn valid_time(seconds: i64, nanos: i32) -> bool {
    (-62_135_596_800..=253_402_300_799).contains(&seconds) && (0..1_000_000_000).contains(&nanos)
}

fn command_digest(
    domain: &[u8],
    phase: &str,
    tenant: &TenantAccount,
    key: &SessionKey,
    attempt: &str,
    caller: &SubjectPrincipal,
    original: &[u8],
) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(domain);
    put_str(&mut digest, phase);
    put_session(&mut digest, tenant, key, attempt);
    put_str(&mut digest, &caller.to_string());
    put_bytes(&mut digest, original);
    digest.finalize().into()
}

/// Digest of one exact StartExecutionAttempt under the scheduler role.
pub(super) fn start_command_digest(pins: &StartCommandPins) -> Result<[u8; 32], GrantError> {
    let command: wire::StartExecutionAttempt = decode_command(&pins.original)?;
    if command.attempt_number == 0
        || command.restored_checkpoint.is_set()
        || command
            .authenticated_remote_subject
            .as_deref()
            .is_none_or(|subject| subject.trim().is_empty())
        || command.session_execution_plan_digest.algorithm != "sha256"
        || command.session_execution_plan_digest.value.len() != 32
        || command.host_artifact_ref.digest.algorithm != "sha256"
        || command.host_artifact_ref.digest.value.len() != 32
        || !(1..=4096).contains(&command.host_artifact_ref.storage_ref.value.len())
        || !command.started_at.is_set()
        || !valid_time(command.started_at.seconds, command.started_at.nanos)
    {
        return Err(GrantError::Denied);
    }
    require_command_identity(
        &pins.key,
        &pins.attempt,
        &command.session_id,
        &command.execution_attempt_id,
    )?;
    Ok(command_digest(
        START_COMMAND_DOMAIN,
        START_PHASE,
        &pins.tenant,
        &pins.key,
        &pins.attempt,
        &pins.caller,
        &pins.original,
    ))
}

/// Digest of one exact EndExecutionAttempt under the exit-observer role.
pub(super) fn end_command_digest(pins: &EndCommandPins) -> Result<[u8; 32], GrantError> {
    let command: wire::EndExecutionAttempt = decode_command(&pins.original)?;
    if command
        .outcome
        .as_known()
        .is_none_or(|outcome| outcome == wire::AttemptOutcome::ATTEMPT_OUTCOME_UNSPECIFIED)
        || !command.ended_at.is_set()
        || !valid_time(command.ended_at.seconds, command.ended_at.nanos)
    {
        return Err(GrantError::Denied);
    }
    require_command_identity(
        &pins.key,
        &pins.attempt,
        &command.session_id,
        &command.execution_attempt_id,
    )?;
    Ok(command_digest(
        END_COMMAND_DOMAIN,
        END_PHASE,
        &pins.tenant,
        &pins.key,
        &pins.attempt,
        &pins.caller,
        &pins.original,
    ))
}

/// Digest of a recovered exit: validated end command plus the Started digest.
pub(super) fn recovered_exit_digest(pins: &RecoveredExitPins) -> Result<[u8; 32], GrantError> {
    let end = end_command_digest(&pins.end)?;
    let mut digest = Sha256::new();
    digest.update(RECOVERED_EXIT_DOMAIN);
    digest.update(end);
    digest.update(pins.start_digest);
    Ok(digest.finalize().into())
}

#[cfg(test)]
mod tests;
