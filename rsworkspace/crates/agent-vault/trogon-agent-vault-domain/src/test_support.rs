//! Fixtures shared by the stream tests: stable ids and event builders.

use trogon_decider::Evolve;
use trogonai_agent_vault_proto::v1alpha1;

use crate::domain::{
    AgentId, AttemptId, CardEffect, Currency, GrantId, ItemId, ItemKind, Money, PrincipalId, ProfileId, ProjectId,
    SessionId, UseFailureReason, UseKind, VariableName, VaultId,
};
use crate::evidence::{AdmissionEvidence, GrantEvidence, UseEvidence};
use crate::grant::GrantState;
use crate::item::ItemState;
use crate::vault::VaultState;

pub fn project() -> ProjectId {
    ProjectId::parse("proj_1").unwrap()
}

pub fn owner() -> PrincipalId {
    PrincipalId::parse("person_1").unwrap()
}

pub fn stranger() -> PrincipalId {
    PrincipalId::parse("person_2").unwrap()
}

pub fn agent() -> AgentId {
    AgentId::parse("agent_9").unwrap()
}

pub fn session() -> SessionId {
    SessionId::parse("session_1").unwrap()
}

pub fn profile() -> ProfileId {
    ProfileId::parse("profile_1").unwrap()
}

pub fn vault() -> VaultId {
    VaultId::for_owner(&project(), &owner())
}

pub fn item(n: u8) -> ItemId {
    ItemId::parse(&format!("itm_018f0000-0000-7000-8000-0000000000{n:02}")).unwrap()
}

pub fn attempt(n: u8) -> AttemptId {
    AttemptId::parse(&format!("att_018f0000-0000-7000-8000-1000000000{n:02}")).unwrap()
}

pub fn grant(item_id: &ItemId, kind: UseKind) -> GrantId {
    GrantId::for_use(item_id, &agent(), kind)
}

pub fn var(name: &str) -> VariableName {
    VariableName::parse(name).unwrap()
}

pub fn usd(minor: u64) -> Money {
    Money::new(minor, Currency::parse("USD").unwrap()).unwrap()
}

fn vault_event(payload: impl Into<trogonai_agent_vault_proto::AgentVaultEventCase>) -> v1alpha1::AgentVaultEvent {
    v1alpha1::AgentVaultEvent {
        event: Some(payload.into()),
    }
}

fn item_event(payload: impl Into<trogonai_agent_vault_proto::VaultItemEventCase>) -> v1alpha1::VaultItemEvent {
    v1alpha1::VaultItemEvent {
        event: Some(payload.into()),
    }
}

fn grant_event(payload: impl Into<trogonai_agent_vault_proto::VaultUseGrantEventCase>) -> v1alpha1::VaultUseGrantEvent {
    v1alpha1::VaultUseGrantEvent {
        event: Some(payload.into()),
    }
}

pub fn attempt_event(
    payload: impl Into<trogonai_agent_vault_proto::VaultUseAttemptEventCase>,
) -> v1alpha1::VaultUseAttemptEvent {
    v1alpha1::VaultUseAttemptEvent {
        event: Some(payload.into()),
    }
}

// Vault stream events.

pub fn opened() -> v1alpha1::AgentVaultEvent {
    vault_event(v1alpha1::AgentVaultOpened {
        vault_id: vault().to_proto().into(),
        project_id: project().to_proto().into(),
        owner_principal_id: owner().to_proto().into(),
        identity_version: Some(VaultId::IDENTITY_VERSION.into()),
    })
}

pub fn closed() -> v1alpha1::AgentVaultEvent {
    vault_event(v1alpha1::AgentVaultClosed {
        vault_id: vault().to_proto().into(),
    })
}

pub fn admitted(item_id: &ItemId, kind: ItemKind, variable: Option<&str>) -> v1alpha1::AgentVaultEvent {
    vault_event(v1alpha1::VaultItemAdmitted {
        vault_id: vault().to_proto().into(),
        item_id: item_id.to_proto().into(),
        item_kind: kind.to_proto(),
        variable_name: variable.map(str::to_string),
    })
}

pub fn released(item_id: &ItemId) -> v1alpha1::AgentVaultEvent {
    vault_event(v1alpha1::VaultItemReleased {
        vault_id: vault().to_proto().into(),
        item_id: item_id.to_proto().into(),
    })
}

// Item stream events.

pub fn login_reserved(item_id: &ItemId) -> v1alpha1::VaultItemEvent {
    item_event(v1alpha1::LoginReserved {
        item_id: item_id.to_proto().into(),
        vault_id: vault().to_proto().into(),
        project_id: project().to_proto().into(),
        profile_id: profile().to_proto().into(),
        websites: vec!["login.example.com".to_string()],
        usage_hint: None,
    })
}

pub fn card_reserved(item_id: &ItemId) -> v1alpha1::VaultItemEvent {
    item_event(v1alpha1::PaymentCardReserved {
        item_id: item_id.to_proto().into(),
        vault_id: vault().to_proto().into(),
        project_id: project().to_proto().into(),
        profile_id: profile().to_proto().into(),
        usage_hint: None,
        capture_ref: Some("capture-1".to_owned()),
    })
}

pub fn contact_reserved(item_id: &ItemId) -> v1alpha1::VaultItemEvent {
    item_event(v1alpha1::ContactReserved {
        item_id: item_id.to_proto().into(),
        vault_id: vault().to_proto().into(),
        project_id: project().to_proto().into(),
        profile_id: profile().to_proto().into(),
        usage_hint: None,
    })
}

pub fn env_reserved(item_id: &ItemId, name: &str) -> v1alpha1::VaultItemEvent {
    item_event(v1alpha1::EnvironmentSecretReserved {
        item_id: item_id.to_proto().into(),
        vault_id: vault().to_proto().into(),
        project_id: project().to_proto().into(),
        variable_name: name.to_string(),
        label: None,
        usage_hint: None,
    })
}

pub fn secret_stored(item_id: &ItemId) -> v1alpha1::VaultItemEvent {
    item_event(v1alpha1::VaultItemSecretStored {
        item_id: item_id.to_proto().into(),
        secret_ref: "secret-ref-1".to_string(),
        secret_version: 1,
    })
}

pub fn secret_replaced(item_id: &ItemId, version: u32) -> v1alpha1::VaultItemEvent {
    item_event(v1alpha1::VaultItemSecretReplaced {
        item_id: item_id.to_proto().into(),
        secret_ref: format!("secret-ref-{version}"),
        secret_version: version,
    })
}

pub fn tokenized(item_id: &ItemId) -> v1alpha1::VaultItemEvent {
    item_event(v1alpha1::PaymentCardTokenized {
        item_id: item_id.to_proto().into(),
        processor_token_ref: "token-ref-1".to_string(),
        last_four: "4242".to_string(),
        expiry: crate::domain::CardExpiry::new(12, 2030).unwrap().to_proto().into(),
    })
}

pub fn verified(item_id: &ItemId) -> v1alpha1::VaultItemEvent {
    item_event(v1alpha1::PaymentCardVerified {
        item_id: item_id.to_proto().into(),
        processor_token_ref: "token-ref-1".to_string(),
    })
}

pub fn effect_dispatched(item_id: &ItemId, effect: CardEffect, dispatch: &str, claim: u32) -> v1alpha1::VaultItemEvent {
    item_event(v1alpha1::PaymentCardEffectDispatched {
        item_id: item_id.to_proto().into(),
        effect: effect.to_proto(),
        dispatch_id: dispatch.to_string(),
        claim_number: claim,
    })
}

pub fn replacement_requested(item_id: &ItemId, capture: &str, number: u32) -> v1alpha1::VaultItemEvent {
    item_event(v1alpha1::PaymentCardReplacementRequested {
        item_id: item_id.to_proto().into(),
        capture_ref: capture.to_string(),
        replacement_number: number,
    })
}

pub fn replacement_tokenized(item_id: &ItemId, token: &str, number: u32) -> v1alpha1::VaultItemEvent {
    item_event(v1alpha1::PaymentCardReplacementTokenized {
        item_id: item_id.to_proto().into(),
        replacement_number: number,
        processor_token_ref: token.to_string(),
        last_four: "1111".to_string(),
        expiry: crate::domain::CardExpiry::new(1, 2031).unwrap().to_proto().into(),
    })
}

pub fn replacement_verified(item_id: &ItemId, token: &str, number: u32) -> v1alpha1::VaultItemEvent {
    item_event(v1alpha1::PaymentCardReplacementVerified {
        item_id: item_id.to_proto().into(),
        replacement_number: number,
        processor_token_ref: token.to_string(),
    })
}

pub fn replacement_failed(
    item_id: &ItemId,
    number: u32,
    reason: crate::domain::ReplacementFailureReason,
) -> v1alpha1::VaultItemEvent {
    item_event(v1alpha1::PaymentCardReplacementFailed {
        item_id: item_id.to_proto().into(),
        replacement_number: number,
        reason: reason.to_proto(),
    })
}

pub fn replacement_completed(item_id: &ItemId, number: u32) -> v1alpha1::VaultItemEvent {
    item_event(v1alpha1::PaymentCardReplacementCompleted {
        item_id: item_id.to_proto().into(),
        replacement_number: number,
    })
}

pub fn activated(item_id: &ItemId) -> v1alpha1::VaultItemEvent {
    item_event(v1alpha1::VaultItemActivated {
        item_id: item_id.to_proto().into(),
    })
}

pub fn disabled(item_id: &ItemId) -> v1alpha1::VaultItemEvent {
    item_event(v1alpha1::VaultItemDisabled {
        item_id: item_id.to_proto().into(),
    })
}

pub fn write_aborted(item_id: &ItemId, reason: crate::domain::WriteAbortReason) -> v1alpha1::VaultItemEvent {
    item_event(v1alpha1::VaultItemWriteAborted {
        item_id: item_id.to_proto().into(),
        reason: reason.to_proto(),
    })
}

pub fn destruction_scheduled(item_id: &ItemId) -> v1alpha1::VaultItemEvent {
    item_event(v1alpha1::VaultItemDestructionScheduled {
        item_id: item_id.to_proto().into(),
    })
}

pub fn destroyed(item_id: &ItemId) -> v1alpha1::VaultItemEvent {
    item_event(v1alpha1::VaultItemDestroyed {
        item_id: item_id.to_proto().into(),
    })
}

/// An active login with a stored secret.
pub fn active_login(item_id: &ItemId) -> Vec<v1alpha1::VaultItemEvent> {
    vec![login_reserved(item_id), secret_stored(item_id), activated(item_id)]
}

/// An active environment secret with a stored secret.
pub fn active_env(item_id: &ItemId, name: &str) -> Vec<v1alpha1::VaultItemEvent> {
    vec![env_reserved(item_id, name), secret_stored(item_id), activated(item_id)]
}

pub fn active_card(item_id: &ItemId) -> Vec<v1alpha1::VaultItemEvent> {
    vec![
        card_reserved(item_id),
        tokenized(item_id),
        verified(item_id),
        activated(item_id),
    ]
}

pub fn active_contact(item_id: &ItemId) -> Vec<v1alpha1::VaultItemEvent> {
    vec![contact_reserved(item_id), activated(item_id)]
}

// Grant stream events.

pub fn granted(item_id: &ItemId, kind: UseKind) -> v1alpha1::VaultUseGrantEvent {
    grant_event(v1alpha1::VaultUseGranted {
        grant_id: grant(item_id, kind).to_proto().into(),
        vault_id: vault().to_proto().into(),
        project_id: project().to_proto().into(),
        item_id: item_id.to_proto().into(),
        agent_id: agent().to_proto().into(),
        use_kind: kind.to_proto(),
        identity_version: Some(GrantId::IDENTITY_VERSION.into()),
    })
}

pub fn revoked(item_id: &ItemId, kind: UseKind) -> v1alpha1::VaultUseGrantEvent {
    grant_event(v1alpha1::VaultUseGrantRevoked {
        grant_id: grant(item_id, kind).to_proto().into(),
    })
}

// Attempt stream events.

pub fn started(attempt_id: &AttemptId, item_id: &ItemId, kind: UseKind) -> v1alpha1::VaultUseAttemptEvent {
    attempt_event(v1alpha1::VaultUseAttemptStarted {
        attempt_id: attempt_id.to_proto().into(),
        grant_id: grant(item_id, kind).to_proto().into(),
        project_id: project().to_proto().into(),
        item_id: item_id.to_proto().into(),
        agent_id: agent().to_proto().into(),
        session_id: session().to_proto().into(),
        use_kind: kind.to_proto(),
        charge: (kind == UseKind::CardCharge).then(|| usd(1250).to_proto()).into(),
        origin: None,
        submit: None,
    })
}

/// A started contact attempt whose request named `origin` and asked to submit.
pub fn started_submitting(attempt_id: &AttemptId, item_id: &ItemId, origin: &str) -> v1alpha1::VaultUseAttemptEvent {
    let mut event = started_on(attempt_id, item_id, UseKind::ContactFill, origin);
    if let Some(trogonai_agent_vault_proto::VaultUseAttemptEventCase::VaultUseAttemptStarted(e)) = event.event.as_mut()
    {
        e.submit = Some(true);
    }
    event
}

/// A started attempt whose request named `origin`.
pub fn started_on(
    attempt_id: &AttemptId,
    item_id: &ItemId,
    kind: UseKind,
    origin: &str,
) -> v1alpha1::VaultUseAttemptEvent {
    let mut event = started(attempt_id, item_id, kind);
    if let Some(trogonai_agent_vault_proto::VaultUseAttemptEventCase::VaultUseAttemptStarted(e)) = event.event.as_mut()
    {
        e.origin = Some(origin.to_owned());
    }
    event
}

pub fn dispatched(
    attempt_id: &AttemptId,
    item_id: &ItemId,
    dispatch: &str,
    claim: u32,
) -> v1alpha1::VaultUseAttemptEvent {
    attempt_event(v1alpha1::VaultUseAttemptDispatched {
        attempt_id: attempt_id.to_proto().into(),
        item_id: item_id.to_proto().into(),
        dispatch_id: dispatch.to_string(),
        claim_number: claim,
    })
}

pub fn signed_in(attempt_id: &AttemptId, item_id: &ItemId) -> v1alpha1::VaultUseAttemptEvent {
    attempt_event(v1alpha1::LoginSignedIn {
        attempt_id: attempt_id.to_proto().into(),
        item_id: item_id.to_proto().into(),
        website: "login.example.com".to_string(),
    })
}

pub fn sign_in_failed(
    attempt_id: &AttemptId,
    item_id: &ItemId,
    reason: UseFailureReason,
) -> v1alpha1::VaultUseAttemptEvent {
    attempt_event(v1alpha1::LoginSignInFailed {
        attempt_id: attempt_id.to_proto().into(),
        item_id: item_id.to_proto().into(),
        reason: reason.to_proto(),
    })
}

// States.

pub fn fold<S, E>(events: impl IntoIterator<Item = E>) -> S
where
    S: Default + Evolve<E>,
    <S as Evolve<E>>::Error: std::fmt::Debug,
{
    events
        .into_iter()
        .fold(S::default(), |state, event| state.evolve(&event).unwrap())
}

pub fn vault_with(events: impl IntoIterator<Item = v1alpha1::AgentVaultEvent>) -> VaultState {
    fold(events)
}

pub fn item_with(events: impl IntoIterator<Item = v1alpha1::VaultItemEvent>) -> ItemState {
    fold(events)
}

pub fn grant_with(events: impl IntoIterator<Item = v1alpha1::VaultUseGrantEvent>) -> GrantState {
    fold(events)
}

/// A vault that admitted `item_id` as `kind`, and the evidence of it.
pub fn admission(item_id: &ItemId, kind: ItemKind, variable: Option<&str>) -> AdmissionEvidence {
    let state = vault_with([opened(), admitted(item_id, kind, variable)]);
    AdmissionEvidence::from_vault(&state, item_id).unwrap()
}

/// Grant evidence for an item that went through `item_events`.
pub fn grant_evidence(item_id: &ItemId, kind: ItemKind, item_events: Vec<v1alpha1::VaultItemEvent>) -> GrantEvidence {
    let variable = (kind == ItemKind::EnvironmentSecret).then_some("OPENAI_API_KEY");
    let vault = vault_with([opened(), admitted(item_id, kind, variable)]);
    GrantEvidence::from_streams(&vault, &item_with(item_events), &owner()).unwrap()
}

/// Use evidence for a live grant on an active item.
pub fn use_evidence(item_id: &ItemId, kind: ItemKind, item_events: Vec<v1alpha1::VaultItemEvent>) -> UseEvidence {
    let variable = (kind == ItemKind::EnvironmentSecret).then_some("OPENAI_API_KEY");
    let vault = vault_with([opened(), admitted(item_id, kind, variable)]);
    let grant = grant_with([granted(item_id, kind.use_kind())]);
    UseEvidence::from_streams(&vault, &grant, &item_with(item_events), &agent(), kind.use_kind()).unwrap()
}
