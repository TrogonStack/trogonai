use std::future::Future;

use trogon_credential_domain::RuntimeServiceId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuthorizationAttemptId, AuthorizationAttemptRef, ConnectionId, StageDiscardTerminalOutcome,
    StagePromotionProtection,
};
use trogonai_identity_proto::trogonai::secrets::v1alpha1::{SecretRef, SecretVersionRef};
use trogonai_secrets_credentials_proto::v1alpha1::TokenBundle;

use super::error::StageError;
use crate::{ReleaseCaller, TenantAccount};

/// The staged exchange methods admitted to the registered connections service.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StageMethod {
    GetStagedTokenBundle,
    ProtectStagePromotion,
    PromoteTokenBundle,
    CloseStage,
}

impl StageMethod {
    pub const ALL: [Self; 4] = [
        Self::GetStagedTokenBundle,
        Self::ProtectStagePromotion,
        Self::PromoteTokenBundle,
        Self::CloseStage,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::GetStagedTokenBundle => "GetStagedTokenBundle",
            Self::ProtectStagePromotion => "ProtectStagePromotion",
            Self::PromoteTokenBundle => "PromoteTokenBundle",
            Self::CloseStage => "CloseStage",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|method| method.name() == name)
    }
}

/// The caller read from a protected staged-exchange subject.
///
/// The tenant is the subject's first token and the service is the
/// `service.{id}` principal. Nothing in the payload participates.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StageCaller {
    tenant: TenantAccount,
    service: RuntimeServiceId,
}

impl StageCaller {
    pub fn from_subject(subject: &str, method: StageMethod) -> Result<Self, StageError> {
        let tokens: Vec<&str> = subject.split('.').collect();
        let [tenant, "secrets", "v1", kind, id, "SecretExchangeService", actual] = tokens[..] else {
            return Err(StageError::Denied);
        };
        if actual != method.name() {
            return Err(StageError::Denied);
        }
        let caller = ReleaseCaller::from_route_tokens(tenant, kind, id).map_err(|_| StageError::Denied)?;
        Ok(Self {
            tenant: caller.tenant().clone(),
            service: caller.runtime_service().clone(),
        })
    }

    pub fn tenant(&self) -> &TenantAccount {
        &self.tenant
    }

    pub fn service(&self) -> &RuntimeServiceId {
        &self.service
    }
}

/// A caller that the live authority admitted for the exact attempt.
#[derive(Clone, Debug, PartialEq)]
pub struct AdmittedStageCaller {
    pub caller: StageCaller,
    pub attempt_ref: AuthorizationAttemptRef,
}

/// The provider-account claim standing required by promotion protection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StageClaimState {
    Missing,
    Held,
    Bound,
}

/// The custody-issued live target for a staged bundle.
#[derive(Clone, Debug, PartialEq)]
pub enum StageTarget {
    Fresh {
        connection_id: ConnectionId,
    },
    Reconnect {
        connection_id: ConnectionId,
        live_secret_ref: SecretRef,
        /// The authorization generation the activation must carry.
        authorization_generation: u64,
    },
}

impl StageTarget {
    pub fn connection_id(&self) -> &ConnectionId {
        match self {
            Self::Fresh { connection_id } | Self::Reconnect { connection_id, .. } => connection_id,
        }
    }

    pub fn authorization_generation(&self) -> u64 {
        match self {
            Self::Fresh { .. } => 1,
            Self::Reconnect {
                authorization_generation,
                ..
            } => *authorization_generation,
        }
    }
}

/// The authoritative terminal observation of an authorization attempt.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StageTerminalAttempt {
    pub revision: u64,
    pub outcome: StageDiscardTerminalOutcome,
}

/// Authoritative attempt facts used to admit a staged operation.
#[derive(Clone, Debug, PartialEq)]
pub struct AttemptStageFacts {
    pub attempt_ref: AuthorizationAttemptRef,
    pub target: StageTarget,
    pub captured_staged_ref: Option<SecretVersionRef>,
    pub claim: StageClaimState,
    pub terminal: Option<StageTerminalAttempt>,
}

/// The committed connection activation that authorizes promotion.
#[derive(Clone, Debug, PartialEq)]
pub struct CommittedActivation {
    pub connection_id: ConnectionId,
    pub attempt_id: AuthorizationAttemptId,
    pub authorization_generation: u64,
    pub protection: StagePromotionProtection,
    pub live_secret_ref: SecretRef,
}

/// Live authority for caller admission, attempt facts and committed activation.
///
/// The secrets service does not own authorization attempts, claims or
/// connections. The integrating service supplies this port from those
/// authoritative stores; implementations must fail closed.
pub trait StageAuthority: Send + Sync {
    fn admit(
        &self,
        caller: &StageCaller,
        attempt_ref: &AuthorizationAttemptRef,
    ) -> impl Future<Output = Result<AttemptStageFacts, StageError>> + Send;

    fn activation(
        &self,
        protection: &StagePromotionProtection,
    ) -> impl Future<Output = Result<Option<CommittedActivation>, StageError>> + Send;
}

/// The material move performed at promotion.
#[derive(Clone, Debug, PartialEq)]
pub struct StageMaterialPromotion {
    pub staged_bundle_ref: SecretVersionRef,
    pub live_secret_ref: SecretRef,
    /// The exact live version from the history used to plan a reconnect.
    /// A fresh promotion has no live predecessor and creates version 1.
    pub expected_live_version: Option<SecretVersionRef>,
    pub live_bundle_generation: u64,
    pub bundle: TokenBundle,
}

/// The live version a compare-and-set write produced.
#[derive(Clone, Debug, PartialEq)]
pub struct PromotedStageMaterial {
    pub live_bundle_ref: SecretVersionRef,
}

/// Opens the protected staged bundle, re-seals it under the live binding and
/// compare-and-set writes it. Implementations must not expose token material.
pub trait StageMaterial: Send + Sync {
    fn promote(
        &self,
        request: StageMaterialPromotion,
    ) -> impl Future<Output = Result<PromotedStageMaterial, StageError>> + Send;

    fn destroy(&self, staged_bundle_ref: &SecretVersionRef) -> impl Future<Output = Result<(), StageError>> + Send;
}
