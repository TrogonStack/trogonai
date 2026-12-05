//! ProviderApp aggregate: client registrations and their lifecycle.
//!
//! One stream per app, at platform scope or in the owning project. Reservation
//! is `NoStream`; every later command uses the observed revision. The fold
//! keeps client identity, lifecycle, discovery, and cleanup facts, never
//! credential material.

use buffa::{Message as _, MessageName as _};
use trogon_decider::{Decider, Decision, Evolve, WritePrecondition};
use trogon_decider_runtime::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventIdentity, EventPayloadError, EventType,
};
use trogonai_proto::connections::provider_apps::state::v1alpha1::{self as state_v1, ProviderApp};
use trogonai_proto::connections::provider_apps::v1alpha1 as v1;
use trogonai_proto::connections::types::v1alpha1 as types;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProviderAppEvolveError {
    #[error("app stream already has a genesis event")]
    AlreadyReserved,
    #[error("app stream has no genesis event")]
    MissingGenesis,
    #[error("app lifecycle does not allow this event")]
    LifecycleConflict,
    #[error("app event is missing its payload")]
    MissingEvent,
    #[error("app event is invalid: {0}")]
    Invalid(String),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProviderAppDecideError {
    #[error("app already exists")]
    AlreadyExists,
    #[error("app does not exist")]
    NotFound,
    #[error("app lifecycle does not allow this command")]
    LifecycleConflict,
    #[error("app id is required")]
    MissingAppId,
    #[error("connector id is required")]
    MissingConnectorId,
    #[error("issuer is required")]
    MissingIssuer,
    #[error("origin and resource parent disagree")]
    ParentMismatch,
    #[error("registration kind is required")]
    MissingKind,
    #[error("registration kind does not match the reserved issuer")]
    IssuerMismatch,
    #[error("discovery snapshot is required for this registration kind")]
    MissingDiscovery,
    #[error("discovery snapshot digest does not match")]
    DiscoveryMismatch,
    #[error("credential role is not present on this registration")]
    RoleNotFound,
    #[error("cleanup step was already recorded")]
    CleanupAlreadyRecorded,
}

/// Folded state of one ProviderApp stream.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProviderAppState(pub state_v1::State);

impl ProviderAppState {
    pub fn present(&self) -> Option<&ProviderApp> {
        match &self.0.state {
            Some(state_v1::state::State::Present(app)) => Some(app),
            _ => None,
        }
    }

    fn into_present(self) -> Option<ProviderApp> {
        match self.0.state {
            Some(state_v1::state::State::Present(app)) => Some(*app),
            _ => None,
        }
    }
}

/// One event on a ProviderApp stream.
#[derive(Clone, Debug, PartialEq)]
pub struct ProviderAppEvent(pub v1::ProviderAppEvent);

impl ProviderAppEvent {
    pub fn into_inner(self) -> v1::ProviderAppEvent {
        self.0
    }
}

/// Reserve command for a new ProviderApp stream.
#[derive(Clone, Debug, PartialEq)]
pub struct ReserveApp(pub v1::ReserveProviderApp);

/// Any command that advances an existing ProviderApp stream.
#[derive(Clone, Debug, PartialEq)]
pub enum UpdateApp {
    Activate(v1::ActivateProviderApp),
    FailRegistration(v1::FailProviderAppRegistration),
    RecordDiscovery(v1::RecordProviderAppDiscovery),
    Disable(v1::DisableProviderApp),
    Enable(v1::EnableProviderApp),
    Degrade(v1::DegradeProviderApp),
    Recover(v1::RecoverProviderApp),
    RotateCredential(v1::RotateProviderAppCredential),
    Revoke(v1::RevokeProviderApp),
    RecordCleanup(v1::RecordProviderAppCleanup),
}

fn app_id(value: &types::ProviderAppId) -> Result<&str, ProviderAppDecideError> {
    let value = value.value.as_str();
    if value.is_empty() {
        return Err(ProviderAppDecideError::MissingAppId);
    }
    Ok(value)
}

fn connector_id(value: &types::ConnectorId) -> Result<&str, ProviderAppDecideError> {
    let value = value.value.as_str();
    if value.is_empty() {
        return Err(ProviderAppDecideError::MissingConnectorId);
    }
    Ok(value)
}

fn issuer(value: &types::Issuer) -> Result<&str, ProviderAppDecideError> {
    let value = value.value.as_str();
    if value.is_empty() {
        return Err(ProviderAppDecideError::MissingIssuer);
    }
    Ok(value)
}

fn parent_matches_origin(origin: i32, parent: &types::ProviderAppParent) -> bool {
    let platform = matches!(parent.scope, Some(types::provider_app_parent::Scope::Platform(_)));
    (origin == v1::ProviderAppOrigin::PlatformManaged as i32) == platform
}

fn lifecycle(app: &ProviderApp) -> i32 {
    app.lifecycle.to_i32()
}

fn kind_issuer(kind: &v1::ProviderAppKind) -> Option<&types::Issuer> {
    match kind.kind.as_ref()? {
        v1::provider_app_kind::Kind::OauthClient(app) => app.issuer.as_option(),
        v1::provider_app_kind::Kind::ClientIdMetadataDocument(app) => app.issuer.as_option(),
        v1::provider_app_kind::Kind::InstallationApp(app) => app.issuer.as_option(),
        v1::provider_app_kind::Kind::DynamicClient(app) => app.issuer.as_option(),
        v1::provider_app_kind::Kind::GrantClient(app) => app.issuer.as_option(),
    }
}

fn kind_has_role(kind: &v1::ProviderAppKind, role: i32) -> bool {
    match kind.kind.as_ref() {
        Some(v1::provider_app_kind::Kind::OauthClient(app)) => match role {
            x if x == v1::ProviderAppCredentialRole::ClientSecret as i32 => app.client_secret.is_set(),
            x if x == v1::ProviderAppCredentialRole::SigningKey as i32 => app.signing_key.is_set(),
            _ => false,
        },
        Some(v1::provider_app_kind::Kind::ClientIdMetadataDocument(app)) => {
            role == v1::ProviderAppCredentialRole::SigningKey as i32 && app.signing_key.is_set()
        }
        Some(v1::provider_app_kind::Kind::InstallationApp(app)) => {
            role == v1::ProviderAppCredentialRole::PrivateKey as i32 && app.private_key.is_set()
        }
        Some(v1::provider_app_kind::Kind::DynamicClient(app)) => match role {
            x if x == v1::ProviderAppCredentialRole::ClientSecret as i32 => app.client_secret.is_set(),
            x if x == v1::ProviderAppCredentialRole::SigningKey as i32 => app.signing_key.is_set(),
            _ => false,
        },
        Some(v1::provider_app_kind::Kind::GrantClient(app)) => match app.client_authentication.as_ref() {
            Some(v1::grant_client_app::ClientAuthentication::ClientSecretBasic(_))
            | Some(v1::grant_client_app::ClientAuthentication::ClientSecretPost(_)) => {
                role == v1::ProviderAppCredentialRole::ClientSecret as i32
            }
            Some(v1::grant_client_app::ClientAuthentication::SigningKey(_)) => {
                role == v1::ProviderAppCredentialRole::SigningKey as i32
            }
            None => false,
        },
        None => false,
    }
}

fn replace_role_credential(
    kind: &mut v1::ProviderAppKind,
    role: i32,
    credential: &trogonai_proto::secrets::v1alpha1::SecretRef,
) -> bool {
    match kind.kind.as_mut() {
        Some(v1::provider_app_kind::Kind::OauthClient(app)) => match role {
            x if x == v1::ProviderAppCredentialRole::ClientSecret as i32 => {
                app.client_secret = credential.clone().into();
                true
            }
            x if x == v1::ProviderAppCredentialRole::SigningKey as i32 => {
                app.signing_key = credential.clone().into();
                true
            }
            _ => false,
        },
        Some(v1::provider_app_kind::Kind::ClientIdMetadataDocument(app))
            if role == v1::ProviderAppCredentialRole::SigningKey as i32 =>
        {
            app.signing_key = credential.clone().into();
            true
        }
        Some(v1::provider_app_kind::Kind::InstallationApp(app))
            if role == v1::ProviderAppCredentialRole::PrivateKey as i32 =>
        {
            app.private_key = credential.clone().into();
            true
        }
        Some(v1::provider_app_kind::Kind::DynamicClient(app)) => match role {
            x if x == v1::ProviderAppCredentialRole::ClientSecret as i32 => {
                app.client_secret = credential.clone().into();
                true
            }
            x if x == v1::ProviderAppCredentialRole::SigningKey as i32 => {
                app.signing_key = credential.clone().into();
                true
            }
            _ => false,
        },
        Some(v1::provider_app_kind::Kind::GrantClient(app)) => match app.client_authentication.as_mut() {
            Some(v1::grant_client_app::ClientAuthentication::ClientSecretBasic(existing))
                if role == v1::ProviderAppCredentialRole::ClientSecret as i32 =>
            {
                **existing = credential.clone();
                true
            }
            Some(v1::grant_client_app::ClientAuthentication::ClientSecretPost(existing))
                if role == v1::ProviderAppCredentialRole::ClientSecret as i32 =>
            {
                **existing = credential.clone();
                true
            }
            Some(v1::grant_client_app::ClientAuthentication::SigningKey(existing))
                if role == v1::ProviderAppCredentialRole::SigningKey as i32 =>
            {
                **existing = credential.clone();
                true
            }
            _ => false,
        },
        _ => false,
    }
}

impl Evolve<ProviderAppEvent> for ProviderAppState {
    type Error = ProviderAppEvolveError;

    fn evolve(self, event: &ProviderAppEvent) -> Result<Self, Self::Error> {
        let event = event.0.event.as_ref().ok_or(ProviderAppEvolveError::MissingEvent)?;
        match event {
            v1::provider_app_event::Event::Reserved(reserved) => {
                if self.present().is_some() {
                    return Err(ProviderAppEvolveError::AlreadyReserved);
                }
                let app = ProviderApp {
                    provider_app_id: reserved.provider_app_id.clone(),
                    origin: reserved.origin,
                    connector_id: reserved.connector_id.clone(),
                    issuer: reserved.issuer.clone(),
                    lifecycle: v1::ProviderAppLifecycle::Pending.into(),
                    kind: Default::default(),
                    discovery: Default::default(),
                    degradation_reason: None,
                    revocation_reason: None,
                    registration_failure_reason: None,
                    cleanup: Vec::new(),
                    resource_parent: reserved.resource_parent.clone(),
                };
                Ok(Self(state_v1::State {
                    state: Some(state_v1::state::State::Present(Box::new(app))),
                }))
            }
            v1::provider_app_event::Event::Activated(activated) => {
                let mut app = self.into_present().ok_or(ProviderAppEvolveError::MissingGenesis)?;
                if lifecycle(&app) != v1::ProviderAppLifecycle::Pending as i32 {
                    return Err(ProviderAppEvolveError::LifecycleConflict);
                }
                app.lifecycle = v1::ProviderAppLifecycle::Active.into();
                app.kind = activated.kind.clone();
                app.discovery = activated.discovery.clone();
                Ok(Self(state_v1::State {
                    state: Some(state_v1::state::State::Present(Box::new(app))),
                }))
            }
            v1::provider_app_event::Event::RegistrationFailed(failed) => {
                let mut app = self.into_present().ok_or(ProviderAppEvolveError::MissingGenesis)?;
                if lifecycle(&app) != v1::ProviderAppLifecycle::Pending as i32 {
                    return Err(ProviderAppEvolveError::LifecycleConflict);
                }
                app.lifecycle = v1::ProviderAppLifecycle::Revoked.into();
                app.registration_failure_reason = Some(failed.reason);
                if failed.reason.to_i32() == v1::ProviderAppRegistrationFailureReason::OutcomeUnknown as i32 {
                    app.cleanup.push(state_v1::CleanupRecord {
                        step: v1::ProviderAppCleanupStep::RegistrationDeleted.into(),
                        outcome: trogonai_proto::connections::types::v1alpha1::EffectOutcome::Unknown.into(),
                        obligation: failed.obligation,
                    });
                }
                Ok(Self(state_v1::State {
                    state: Some(state_v1::state::State::Present(Box::new(app))),
                }))
            }
            v1::provider_app_event::Event::DiscoveryRecorded(recorded) => {
                let mut app = self.into_present().ok_or(ProviderAppEvolveError::MissingGenesis)?;
                if !matches!(
                    lifecycle(&app),
                    x if x == v1::ProviderAppLifecycle::Active as i32
                        || x == v1::ProviderAppLifecycle::Disabled as i32
                        || x == v1::ProviderAppLifecycle::Degraded as i32
                ) {
                    return Err(ProviderAppEvolveError::LifecycleConflict);
                }
                app.discovery = recorded.discovery.clone();
                Ok(Self(state_v1::State {
                    state: Some(state_v1::state::State::Present(Box::new(app))),
                }))
            }
            v1::provider_app_event::Event::Disabled(_) => {
                let mut app = self.into_present().ok_or(ProviderAppEvolveError::MissingGenesis)?;
                if lifecycle(&app) != v1::ProviderAppLifecycle::Active as i32 {
                    return Err(ProviderAppEvolveError::LifecycleConflict);
                }
                app.lifecycle = v1::ProviderAppLifecycle::Disabled.into();
                Ok(Self(state_v1::State {
                    state: Some(state_v1::state::State::Present(Box::new(app))),
                }))
            }
            v1::provider_app_event::Event::Enabled(_) => {
                let mut app = self.into_present().ok_or(ProviderAppEvolveError::MissingGenesis)?;
                if lifecycle(&app) != v1::ProviderAppLifecycle::Disabled as i32 {
                    return Err(ProviderAppEvolveError::LifecycleConflict);
                }
                app.lifecycle = v1::ProviderAppLifecycle::Active.into();
                Ok(Self(state_v1::State {
                    state: Some(state_v1::state::State::Present(Box::new(app))),
                }))
            }
            v1::provider_app_event::Event::Degraded(degraded) => {
                let mut app = self.into_present().ok_or(ProviderAppEvolveError::MissingGenesis)?;
                if lifecycle(&app) != v1::ProviderAppLifecycle::Active as i32 {
                    return Err(ProviderAppEvolveError::LifecycleConflict);
                }
                app.lifecycle = v1::ProviderAppLifecycle::Degraded.into();
                app.degradation_reason = Some(degraded.reason);
                Ok(Self(state_v1::State {
                    state: Some(state_v1::state::State::Present(Box::new(app))),
                }))
            }
            v1::provider_app_event::Event::Recovered(_) => {
                let mut app = self.into_present().ok_or(ProviderAppEvolveError::MissingGenesis)?;
                if lifecycle(&app) != v1::ProviderAppLifecycle::Degraded as i32 {
                    return Err(ProviderAppEvolveError::LifecycleConflict);
                }
                app.lifecycle = v1::ProviderAppLifecycle::Active.into();
                app.degradation_reason = None;
                Ok(Self(state_v1::State {
                    state: Some(state_v1::state::State::Present(Box::new(app))),
                }))
            }
            v1::provider_app_event::Event::CredentialRotated(rotated) => {
                let mut app = self.into_present().ok_or(ProviderAppEvolveError::MissingGenesis)?;
                if !matches!(
                    lifecycle(&app),
                    x if x == v1::ProviderAppLifecycle::Active as i32
                        || x == v1::ProviderAppLifecycle::Disabled as i32
                        || x == v1::ProviderAppLifecycle::Degraded as i32
                ) {
                    return Err(ProviderAppEvolveError::LifecycleConflict);
                }
                let Some(kind) = app.kind.as_option_mut() else {
                    return Err(ProviderAppEvolveError::Invalid("app has no kind".to_owned()));
                };
                if !replace_role_credential(kind, rotated.role.to_i32(), &rotated.credential) {
                    return Err(ProviderAppEvolveError::Invalid(
                        "credential role is not present on this registration".to_owned(),
                    ));
                }
                if lifecycle(&app) == v1::ProviderAppLifecycle::Degraded as i32 {
                    app.lifecycle = v1::ProviderAppLifecycle::Active.into();
                    app.degradation_reason = None;
                }
                Ok(Self(state_v1::State {
                    state: Some(state_v1::state::State::Present(Box::new(app))),
                }))
            }
            v1::provider_app_event::Event::Revoked(revoked) => {
                let mut app = self.into_present().ok_or(ProviderAppEvolveError::MissingGenesis)?;
                if lifecycle(&app) == v1::ProviderAppLifecycle::Revoked as i32 {
                    return Err(ProviderAppEvolveError::LifecycleConflict);
                }
                app.lifecycle = v1::ProviderAppLifecycle::Revoked.into();
                app.revocation_reason = Some(revoked.reason);
                Ok(Self(state_v1::State {
                    state: Some(state_v1::state::State::Present(Box::new(app))),
                }))
            }
            v1::provider_app_event::Event::CleanupRecorded(recorded) => {
                let mut app = self.into_present().ok_or(ProviderAppEvolveError::MissingGenesis)?;
                if lifecycle(&app) != v1::ProviderAppLifecycle::Revoked as i32 {
                    return Err(ProviderAppEvolveError::LifecycleConflict);
                }
                if app.cleanup.iter().any(|cleanup| cleanup.step == recorded.step) {
                    return Err(ProviderAppEvolveError::Invalid(
                        "cleanup step was already recorded".to_owned(),
                    ));
                }
                app.cleanup.push(state_v1::CleanupRecord {
                    step: recorded.step,
                    outcome: recorded.outcome,
                    obligation: recorded.obligation,
                });
                Ok(Self(state_v1::State {
                    state: Some(state_v1::state::State::Present(Box::new(app))),
                }))
            }
        }
    }
}

impl ReserveApp {
    fn validate(&self) -> Result<(), ProviderAppDecideError> {
        let command = &self.0;
        app_id(
            command
                .provider_app_id
                .as_option()
                .ok_or(ProviderAppDecideError::MissingAppId)?,
        )?;
        connector_id(
            command
                .connector_id
                .as_option()
                .ok_or(ProviderAppDecideError::MissingConnectorId)?,
        )?;
        issuer(
            command
                .issuer
                .as_option()
                .ok_or(ProviderAppDecideError::MissingIssuer)?,
        )?;
        if command.origin.to_i32() == v1::ProviderAppOrigin::Unspecified as i32 {
            return Err(ProviderAppDecideError::ParentMismatch);
        }
        let parent = command
            .resource_parent
            .as_option()
            .ok_or(ProviderAppDecideError::ParentMismatch)?;
        if !parent_matches_origin(command.origin.to_i32(), parent) {
            return Err(ProviderAppDecideError::ParentMismatch);
        }
        Ok(())
    }
}

impl Decider for ReserveApp {
    type StreamId = str;
    type State = ProviderAppState;
    type Event = ProviderAppEvent;
    type DecideError = ProviderAppDecideError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::NoStream;

    fn stream_id(&self) -> &Self::StreamId {
        self.0
            .provider_app_id
            .as_option()
            .map(|id| id.value.as_str())
            .unwrap_or_default()
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state.present().is_some() {
            return Err(ProviderAppDecideError::AlreadyExists);
        }
        command.validate()?;
        Ok(Decision::event(ProviderAppEvent(v1::ProviderAppEvent {
            event: Some(v1::provider_app_event::Event::Reserved(Box::new(
                v1::ProviderAppReserved {
                    provider_app_id: command.0.provider_app_id.clone(),
                    origin: command.0.origin,
                    connector_id: command.0.connector_id.clone(),
                    issuer: command.0.issuer.clone(),
                    resource_parent: command.0.resource_parent.clone(),
                },
            ))),
        })))
    }
}

impl UpdateApp {
    fn stream_id(&self) -> &str {
        let id = match self {
            UpdateApp::Activate(command) => &command.provider_app_id,
            UpdateApp::FailRegistration(command) => &command.provider_app_id,
            UpdateApp::RecordDiscovery(command) => &command.provider_app_id,
            UpdateApp::Disable(command) => &command.provider_app_id,
            UpdateApp::Enable(command) => &command.provider_app_id,
            UpdateApp::Degrade(command) => &command.provider_app_id,
            UpdateApp::Recover(command) => &command.provider_app_id,
            UpdateApp::RotateCredential(command) => &command.provider_app_id,
            UpdateApp::Revoke(command) => &command.provider_app_id,
            UpdateApp::RecordCleanup(command) => &command.provider_app_id,
        };
        id.as_option().map(|id| id.value.as_str()).unwrap_or_default()
    }

    fn decide(&self, state: &ProviderAppState) -> Result<Decision<Self>, ProviderAppDecideError> {
        let app = state.present().ok_or(ProviderAppDecideError::NotFound)?;
        let current = lifecycle(app);
        let pending = v1::ProviderAppLifecycle::Pending as i32;
        let active = v1::ProviderAppLifecycle::Active as i32;
        let disabled = v1::ProviderAppLifecycle::Disabled as i32;
        let degraded = v1::ProviderAppLifecycle::Degraded as i32;
        let revoked = v1::ProviderAppLifecycle::Revoked as i32;
        let event = match self {
            UpdateApp::Activate(command) => {
                if current != pending {
                    return Err(ProviderAppDecideError::LifecycleConflict);
                }
                let kind = command.kind.as_option().ok_or(ProviderAppDecideError::MissingKind)?;
                if kind_issuer(kind) != app.issuer.as_option() {
                    return Err(ProviderAppDecideError::IssuerMismatch);
                }
                let needs_discovery = matches!(
                    kind.kind,
                    Some(v1::provider_app_kind::Kind::DynamicClient(_))
                        | Some(v1::provider_app_kind::Kind::ClientIdMetadataDocument(_))
                );
                if needs_discovery != command.discovery.is_set() {
                    return Err(ProviderAppDecideError::MissingDiscovery);
                }
                v1::provider_app_event::Event::Activated(Box::new(v1::ProviderAppActivated {
                    provider_app_id: command.provider_app_id.clone(),
                    kind: command.kind.clone(),
                    discovery: command.discovery.clone(),
                    resource_parent: command.resource_parent.clone(),
                }))
            }
            UpdateApp::FailRegistration(command) => {
                if current != pending {
                    return Err(ProviderAppDecideError::LifecycleConflict);
                }
                if command.reason.to_i32() == v1::ProviderAppRegistrationFailureReason::Unspecified as i32 {
                    return Err(ProviderAppDecideError::LifecycleConflict);
                }
                v1::provider_app_event::Event::RegistrationFailed(Box::new(v1::ProviderAppRegistrationFailed {
                    provider_app_id: command.provider_app_id.clone(),
                    reason: command.reason,
                    obligation: command.obligation,
                    resource_parent: command.resource_parent.clone(),
                }))
            }
            UpdateApp::RecordDiscovery(command) => {
                if !matches!(current, x if x == active || x == disabled || x == degraded) {
                    return Err(ProviderAppDecideError::LifecycleConflict);
                }
                if command.discovery.is_unset() {
                    return Err(ProviderAppDecideError::MissingDiscovery);
                }
                v1::provider_app_event::Event::DiscoveryRecorded(Box::new(v1::ProviderAppDiscoveryRecorded {
                    provider_app_id: command.provider_app_id.clone(),
                    discovery: command.discovery.clone(),
                    endpoint_origins_changed: false,
                    resource_parent: command.resource_parent.clone(),
                }))
            }
            UpdateApp::Disable(command) => {
                if current != active {
                    return Err(ProviderAppDecideError::LifecycleConflict);
                }
                v1::provider_app_event::Event::Disabled(Box::new(v1::ProviderAppDisabled {
                    provider_app_id: command.provider_app_id.clone(),
                    resource_parent: command.resource_parent.clone(),
                }))
            }
            UpdateApp::Enable(command) => {
                if current != disabled {
                    return Err(ProviderAppDecideError::LifecycleConflict);
                }
                v1::provider_app_event::Event::Enabled(Box::new(v1::ProviderAppEnabled {
                    provider_app_id: command.provider_app_id.clone(),
                    resource_parent: command.resource_parent.clone(),
                }))
            }
            UpdateApp::Degrade(command) => {
                if current != active {
                    return Err(ProviderAppDecideError::LifecycleConflict);
                }
                if command.reason.to_i32() == v1::ProviderAppDegradationReason::Unspecified as i32 {
                    return Err(ProviderAppDecideError::LifecycleConflict);
                }
                v1::provider_app_event::Event::Degraded(Box::new(v1::ProviderAppDegraded {
                    provider_app_id: command.provider_app_id.clone(),
                    reason: command.reason,
                    resource_parent: command.resource_parent.clone(),
                }))
            }
            UpdateApp::Recover(command) => {
                if current != degraded {
                    return Err(ProviderAppDecideError::LifecycleConflict);
                }
                v1::provider_app_event::Event::Recovered(Box::new(v1::ProviderAppRecovered {
                    provider_app_id: command.provider_app_id.clone(),
                    cause: command.cause,
                    resource_parent: command.resource_parent.clone(),
                }))
            }
            UpdateApp::RotateCredential(command) => {
                if !matches!(current, x if x == active || x == disabled || x == degraded) {
                    return Err(ProviderAppDecideError::LifecycleConflict);
                }
                let kind = app.kind.as_option().ok_or(ProviderAppDecideError::MissingKind)?;
                if !kind_has_role(kind, command.role.to_i32()) {
                    return Err(ProviderAppDecideError::RoleNotFound);
                }
                v1::provider_app_event::Event::CredentialRotated(Box::new(v1::ProviderAppCredentialRotated {
                    provider_app_id: command.provider_app_id.clone(),
                    role: command.role,
                    credential: command.credential.clone(),
                    resource_parent: command.resource_parent.clone(),
                }))
            }
            UpdateApp::Revoke(command) => {
                if current == revoked {
                    return Err(ProviderAppDecideError::LifecycleConflict);
                }
                if command.reason.to_i32() == v1::ProviderAppRevocationReason::Unspecified as i32 {
                    return Err(ProviderAppDecideError::LifecycleConflict);
                }
                v1::provider_app_event::Event::Revoked(Box::new(v1::ProviderAppRevoked {
                    provider_app_id: command.provider_app_id.clone(),
                    reason: command.reason,
                    resource_parent: command.resource_parent.clone(),
                }))
            }
            UpdateApp::RecordCleanup(command) => {
                if current != revoked {
                    return Err(ProviderAppDecideError::LifecycleConflict);
                }
                if app.cleanup.iter().any(|cleanup| cleanup.step == command.step) {
                    return Err(ProviderAppDecideError::CleanupAlreadyRecorded);
                }
                v1::provider_app_event::Event::CleanupRecorded(Box::new(v1::ProviderAppCleanupRecorded {
                    provider_app_id: command.provider_app_id.clone(),
                    step: command.step,
                    outcome: command.outcome,
                    obligation: command.obligation,
                    resource_parent: command.resource_parent.clone(),
                }))
            }
        };
        Ok(Decision::event(ProviderAppEvent(v1::ProviderAppEvent {
            event: Some(event),
        })))
    }
}

impl Decider for UpdateApp {
    type StreamId = str;
    type State = ProviderAppState;
    type Event = ProviderAppEvent;
    type DecideError = ProviderAppDecideError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        UpdateApp::stream_id(self)
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        command.decide(state)
    }
}

impl EventType for ProviderAppEvent {
    type Error = EventPayloadError<buffa::DecodeError>;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        match self.0.event.as_ref() {
            Some(v1::provider_app_event::Event::Reserved(_)) => Ok(v1::ProviderAppReserved::FULL_NAME),
            Some(v1::provider_app_event::Event::Activated(_)) => Ok(v1::ProviderAppActivated::FULL_NAME),
            Some(v1::provider_app_event::Event::RegistrationFailed(_)) => {
                Ok(v1::ProviderAppRegistrationFailed::FULL_NAME)
            }
            Some(v1::provider_app_event::Event::DiscoveryRecorded(_)) => {
                Ok(v1::ProviderAppDiscoveryRecorded::FULL_NAME)
            }
            Some(v1::provider_app_event::Event::Disabled(_)) => Ok(v1::ProviderAppDisabled::FULL_NAME),
            Some(v1::provider_app_event::Event::Enabled(_)) => Ok(v1::ProviderAppEnabled::FULL_NAME),
            Some(v1::provider_app_event::Event::Degraded(_)) => Ok(v1::ProviderAppDegraded::FULL_NAME),
            Some(v1::provider_app_event::Event::Recovered(_)) => Ok(v1::ProviderAppRecovered::FULL_NAME),
            Some(v1::provider_app_event::Event::CredentialRotated(_)) => {
                Ok(v1::ProviderAppCredentialRotated::FULL_NAME)
            }
            Some(v1::provider_app_event::Event::Revoked(_)) => Ok(v1::ProviderAppRevoked::FULL_NAME),
            Some(v1::provider_app_event::Event::CleanupRecorded(_)) => Ok(v1::ProviderAppCleanupRecorded::FULL_NAME),
            None => Err(EventPayloadError::MissingEvent),
        }
    }
}

impl EventEncode for ProviderAppEvent {
    type Error = EventPayloadError<buffa::DecodeError>;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        match self.0.event.as_ref() {
            Some(v1::provider_app_event::Event::Reserved(event)) => Ok(event.encode_to_vec()),
            Some(v1::provider_app_event::Event::Activated(event)) => Ok(event.encode_to_vec()),
            Some(v1::provider_app_event::Event::RegistrationFailed(event)) => Ok(event.encode_to_vec()),
            Some(v1::provider_app_event::Event::DiscoveryRecorded(event)) => Ok(event.encode_to_vec()),
            Some(v1::provider_app_event::Event::Disabled(event)) => Ok(event.encode_to_vec()),
            Some(v1::provider_app_event::Event::Enabled(event)) => Ok(event.encode_to_vec()),
            Some(v1::provider_app_event::Event::Degraded(event)) => Ok(event.encode_to_vec()),
            Some(v1::provider_app_event::Event::Recovered(event)) => Ok(event.encode_to_vec()),
            Some(v1::provider_app_event::Event::CredentialRotated(event)) => Ok(event.encode_to_vec()),
            Some(v1::provider_app_event::Event::Revoked(event)) => Ok(event.encode_to_vec()),
            Some(v1::provider_app_event::Event::CleanupRecorded(event)) => Ok(event.encode_to_vec()),
            None => Err(EventPayloadError::MissingEvent),
        }
    }
}

impl EventDecode for ProviderAppEvent {
    type Error = EventPayloadError<buffa::DecodeError>;

    fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        let decoded = if event.event_type == v1::ProviderAppReserved::FULL_NAME {
            v1::ProviderAppReserved::decode_from_slice(event.payload)
                .map(|event| v1::provider_app_event::Event::Reserved(Box::new(event)))
        } else if event.event_type == v1::ProviderAppActivated::FULL_NAME {
            v1::ProviderAppActivated::decode_from_slice(event.payload)
                .map(|event| v1::provider_app_event::Event::Activated(Box::new(event)))
        } else if event.event_type == v1::ProviderAppRegistrationFailed::FULL_NAME {
            v1::ProviderAppRegistrationFailed::decode_from_slice(event.payload)
                .map(|event| v1::provider_app_event::Event::RegistrationFailed(Box::new(event)))
        } else if event.event_type == v1::ProviderAppDiscoveryRecorded::FULL_NAME {
            v1::ProviderAppDiscoveryRecorded::decode_from_slice(event.payload)
                .map(|event| v1::provider_app_event::Event::DiscoveryRecorded(Box::new(event)))
        } else if event.event_type == v1::ProviderAppDisabled::FULL_NAME {
            v1::ProviderAppDisabled::decode_from_slice(event.payload)
                .map(|event| v1::provider_app_event::Event::Disabled(Box::new(event)))
        } else if event.event_type == v1::ProviderAppEnabled::FULL_NAME {
            v1::ProviderAppEnabled::decode_from_slice(event.payload)
                .map(|event| v1::provider_app_event::Event::Enabled(Box::new(event)))
        } else if event.event_type == v1::ProviderAppDegraded::FULL_NAME {
            v1::ProviderAppDegraded::decode_from_slice(event.payload)
                .map(|event| v1::provider_app_event::Event::Degraded(Box::new(event)))
        } else if event.event_type == v1::ProviderAppRecovered::FULL_NAME {
            v1::ProviderAppRecovered::decode_from_slice(event.payload)
                .map(|event| v1::provider_app_event::Event::Recovered(Box::new(event)))
        } else if event.event_type == v1::ProviderAppCredentialRotated::FULL_NAME {
            v1::ProviderAppCredentialRotated::decode_from_slice(event.payload)
                .map(|event| v1::provider_app_event::Event::CredentialRotated(Box::new(event)))
        } else if event.event_type == v1::ProviderAppRevoked::FULL_NAME {
            v1::ProviderAppRevoked::decode_from_slice(event.payload)
                .map(|event| v1::provider_app_event::Event::Revoked(Box::new(event)))
        } else if event.event_type == v1::ProviderAppCleanupRecorded::FULL_NAME {
            v1::ProviderAppCleanupRecorded::decode_from_slice(event.payload)
                .map(|event| v1::provider_app_event::Event::CleanupRecorded(Box::new(event)))
        } else {
            return Ok(EventDecodeOutcome::Skipped);
        };
        match decoded {
            Ok(event) => Ok(EventDecodeOutcome::Decoded(ProviderAppEvent(v1::ProviderAppEvent {
                event: Some(event),
            }))),
            Err(error) => Err(EventPayloadError::Decode(error)),
        }
    }
}

impl EventIdentity for ProviderAppEvent {}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;
    use trogonai_proto::projects::projects::v1alpha1::ProjectId;

    fn parent() -> types::ProviderAppParent {
        types::ProviderAppParent {
            scope: Some(types::provider_app_parent::Scope::Project(Box::new(
                types::ProjectResourceParent {
                    project_id: ProjectId {
                        value: "project".to_owned(),
                    }
                    .into(),
                },
            ))),
        }
    }

    fn reserve() -> ReserveApp {
        ReserveApp(v1::ReserveProviderApp {
            provider_app_id: types::ProviderAppId {
                value: "app".to_owned(),
            }
            .into(),
            origin: v1::ProviderAppOrigin::CustomerSupplied.into(),
            connector_id: types::ConnectorId {
                value: "linear".to_owned(),
            }
            .into(),
            issuer: types::Issuer {
                value: "https://login.example.invalid".to_owned(),
            }
            .into(),
            resource_parent: parent().into(),
        })
    }

    fn oauth_kind() -> v1::ProviderAppKind {
        v1::ProviderAppKind {
            kind: Some(v1::provider_app_kind::Kind::OauthClient(Box::new(v1::OAuthClientApp {
                client_id: "client".to_owned(),
                client_authentication_method:
                    trogonai_proto::connections::types::v1alpha1::ClientAuthenticationMethod::ClientSecretBasic.into(),
                client_secret: trogonai_proto::secrets::v1alpha1::SecretRef {
                    id: "secret".to_owned(),
                }
                .into(),
                issuer: types::Issuer {
                    value: "https://login.example.invalid".to_owned(),
                }
                .into(),
                ..Default::default()
            }))),
        }
    }

    fn activate() -> UpdateApp {
        UpdateApp::Activate(v1::ActivateProviderApp {
            provider_app_id: types::ProviderAppId {
                value: "app".to_owned(),
            }
            .into(),
            kind: oauth_kind().into(),
            discovery: Default::default(),
            resource_parent: parent().into(),
        })
    }

    fn decide_event<C: Decider<State = ProviderAppState, Event = ProviderAppEvent>>(
        state: &ProviderAppState,
        command: &C,
    ) -> ProviderAppEvent {
        match C::decide(state, command).expect("decide") {
            Decision::Events(events) => events.into_iter().next().expect("one event"),
            _ => panic!("unexpected act decision"),
        }
    }

    fn active_state() -> ProviderAppState {
        let state = ProviderAppState::default();
        let event = decide_event(&state, &reserve());
        let state = state.evolve(&event).expect("reserved");
        let event = decide_event(&state, &activate());
        state.evolve(&event).expect("activated")
    }

    #[test]
    fn reserves_and_activates_an_app() {
        let state = active_state();
        let app = state.present().expect("present app");
        assert_eq!(app.lifecycle.to_i32(), v1::ProviderAppLifecycle::Active as i32);
        assert!(app.kind.is_set());
    }

    #[test]
    fn disable_enable_and_rotate_keep_identity() {
        let state = active_state();
        let disable = UpdateApp::Disable(v1::DisableProviderApp {
            provider_app_id: types::ProviderAppId {
                value: "app".to_owned(),
            }
            .into(),
            resource_parent: parent().into(),
        });
        let event = decide_event(&state, &disable);
        let state = state.evolve(&event).expect("disabled");
        let enable = UpdateApp::Enable(v1::EnableProviderApp {
            provider_app_id: types::ProviderAppId {
                value: "app".to_owned(),
            }
            .into(),
            resource_parent: parent().into(),
        });
        let event = decide_event(&state, &enable);
        let state = state.evolve(&event).expect("enabled");
        let rotate = UpdateApp::RotateCredential(v1::RotateProviderAppCredential {
            provider_app_id: types::ProviderAppId {
                value: "app".to_owned(),
            }
            .into(),
            role: v1::ProviderAppCredentialRole::ClientSecret.into(),
            credential: trogonai_proto::secrets::v1alpha1::SecretRef {
                id: "rotated".to_owned(),
            }
            .into(),
            resource_parent: parent().into(),
        });
        let event = decide_event(&state, &rotate);
        let state = state.evolve(&event).expect("rotated");
        let app = state.present().expect("present app");
        let Some(v1::provider_app_kind::Kind::OauthClient(client)) = app.kind.as_option().and_then(|k| k.kind.as_ref())
        else {
            panic!("expected oauth client");
        };
        assert_eq!(client.client_secret.as_option().map(|r| r.id.as_str()), Some("rotated"));
    }

    #[test]
    fn revokes_and_records_cleanup_once() {
        let state = active_state();
        let revoke = UpdateApp::Revoke(v1::RevokeProviderApp {
            provider_app_id: types::ProviderAppId {
                value: "app".to_owned(),
            }
            .into(),
            reason: v1::ProviderAppRevocationReason::IdentityAbandoned.into(),
            resource_parent: parent().into(),
        });
        let event = decide_event(&state, &revoke);
        let state = state.evolve(&event).expect("revoked");
        let cleanup = UpdateApp::RecordCleanup(v1::RecordProviderAppCleanup {
            provider_app_id: types::ProviderAppId {
                value: "app".to_owned(),
            }
            .into(),
            step: v1::ProviderAppCleanupStep::CredentialsDestroyed.into(),
            outcome: trogonai_proto::connections::types::v1alpha1::EffectOutcome::Confirmed.into(),
            obligation: Default::default(),
            resource_parent: parent().into(),
        });
        let event = decide_event(&state, &cleanup);
        let state = state.evolve(&event).expect("cleanup");
        let app = state.present().expect("present app");
        assert_eq!(app.cleanup.len(), 1);
        let error = <UpdateApp as Decider>::decide(&state, &cleanup).expect_err("duplicate cleanup");
        assert_eq!(error, ProviderAppDecideError::CleanupAlreadyRecorded);
    }

    #[test]
    fn codec_round_trips_reservation() {
        let event = decide_event(&ProviderAppState::default(), &reserve());
        let encoded = event.encode().expect("encode");
        let decoded = match ProviderAppEvent::decode(EventData::new(event.event_type().expect("type"), &encoded))
            .expect("decode")
        {
            EventDecodeOutcome::Decoded(decoded) => decoded,
            other => panic!("unexpected decode outcome: {other:?}"),
        };
        assert_eq!(decoded, event);
    }
}
