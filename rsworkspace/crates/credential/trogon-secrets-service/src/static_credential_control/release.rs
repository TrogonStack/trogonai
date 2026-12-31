use std::future::Future;

use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ConnectorReleaseRef, CredentialRoleName, ProviderSubjectKind,
};
use trogonai_connections_proto::catalog::v1alpha1::{
    AuthenticationMethod, ConnectorDefinition, ConnectorReleaseStanding, CredentialRoleKind, credential_injection,
};
use trogonai_credential_broker_proto::v1alpha1::StaticCredentialKind;

use super::{StaticReleasePortError, UnavailableStaticAuthority};

/// A release read whose immutable definition digest has been verified by the
/// authoritative reader.
#[derive(Clone, Debug, PartialEq)]
pub struct ReviewedStaticRelease {
    pub reference: ConnectorReleaseRef,
    pub standing: ConnectorReleaseStanding,
    pub definition: ConnectorDefinition,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedStaticProfile {
    pub role: CredentialRoleName,
    pub kind: StaticCredentialKind,
    pub actor_subject_kind: ProviderSubjectKind,
}

pub trait StaticReleaseReader: Send + Sync {
    fn release(
        &self,
        reference: &ConnectorReleaseRef,
    ) -> impl Future<Output = Result<ReviewedStaticRelease, StaticReleasePortError>> + Send;
}

impl StaticReleaseReader for UnavailableStaticAuthority {
    async fn release(&self, _reference: &ConnectorReleaseRef) -> Result<ReviewedStaticRelease, StaticReleasePortError> {
        Err(StaticReleasePortError::Unavailable)
    }
}

/// Re-resolves the single static role and injection placement from the
/// reviewed release. Custody does not trust the edge's earlier validation.
pub fn resolve_static_profile(
    kind: StaticCredentialKind,
    release: &ReviewedStaticRelease,
) -> Result<ResolvedStaticProfile, StaticReleasePortError> {
    if release.standing != ConnectorReleaseStanding::Published {
        return Err(StaticReleasePortError::Denied);
    }
    let (method, role_kind) = match kind {
        StaticCredentialKind::ApiKey => (AuthenticationMethod::ApiKey, CredentialRoleKind::ApiKey),
        StaticCredentialKind::Basic => (AuthenticationMethod::Basic, CredentialRoleKind::BasicCredential),
        _ => return Err(StaticReleasePortError::Denied),
    };
    if !release
        .definition
        .authentication_methods
        .iter()
        .any(|candidate| candidate.as_known() == Some(method))
    {
        return Err(StaticReleasePortError::Denied);
    }
    let mut roles = release.definition.credential_roles.iter().filter(|role| {
        role.authentication_method.as_known() == Some(method) && role.kind.as_known() == Some(role_kind)
    });
    let role = roles.next().ok_or(StaticReleasePortError::Denied)?;
    if roles.next().is_some() {
        return Err(StaticReleasePortError::Denied);
    }
    let role_name = role.role.as_option().cloned().ok_or(StaticReleasePortError::Denied)?;
    let proxy = release
        .definition
        .proxy
        .as_option()
        .ok_or(StaticReleasePortError::Denied)?;
    let mut injections = proxy
        .credential_injections
        .iter()
        .filter(|injection| injection.role.as_option() == Some(&role_name));
    let injection = injections.next().ok_or(StaticReleasePortError::Denied)?;
    if injections.next().is_some() {
        return Err(StaticReleasePortError::Denied);
    }
    let placement = injection.placement.as_ref().ok_or(StaticReleasePortError::Denied)?;
    let placement_matches = match kind {
        StaticCredentialKind::ApiKey => !matches!(placement, credential_injection::Placement::Basic(_)),
        StaticCredentialKind::Basic => matches!(placement, credential_injection::Placement::Basic(_)),
        _ => false,
    };
    if !placement_matches {
        return Err(StaticReleasePortError::Denied);
    }
    let actor_subject_kind = release
        .definition
        .identity_probe
        .as_option()
        .and_then(|probe| probe.subject_kind.as_known())
        .filter(|kind| *kind != ProviderSubjectKind::Unspecified)
        .ok_or(StaticReleasePortError::Denied)?;
    Ok(ResolvedStaticProfile {
        role: role_name,
        kind,
        actor_subject_kind,
    })
}
