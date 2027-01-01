use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ConnectionOwner, ConnectorReleaseRef, ProviderAccount, ProviderAccountFingerprint, ProviderAccountIdentityInput,
    ProviderAppRef, ProviderIdentityComponent, ProviderSubjectKind, connection_owner, provider_app_parent,
};

use crate::TenantAccount;

/// Logical owner tags from the account-identity framing contract.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum IdentityOwner {
    Project(String),
    Workspace(String),
    Person(String),
}

impl IdentityOwner {
    fn tag(&self) -> u8 {
        match self {
            Self::Project(_) => 1,
            Self::Workspace(_) => 2,
            Self::Person(_) => 3,
        }
    }

    fn id(&self) -> &str {
        match self {
            Self::Project(id) | Self::Workspace(id) | Self::Person(id) => id,
        }
    }
}

/// ProviderApp namespace tags from the account-identity framing contract.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum IdentityAppBoundary {
    Platform {
        provider_app_id: String,
    },
    Project {
        project_id: String,
        provider_app_id: String,
    },
}

impl IdentityAppBoundary {
    fn tag(&self) -> u8 {
        match self {
            Self::Platform { .. } => 1,
            Self::Project { .. } => 2,
        }
    }

    fn project_id(&self) -> Option<&str> {
        match self {
            Self::Platform { .. } => None,
            Self::Project { project_id, .. } => Some(project_id),
        }
    }

    fn provider_app_id(&self) -> &str {
        match self {
            Self::Platform { provider_app_id } | Self::Project { provider_app_id, .. } => provider_app_id,
        }
    }
}

/// The authenticated boundary values that a probe cannot select.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FingerprintBoundary {
    pub tenant: TenantAccount,
    pub custody_project_id: String,
    pub owner: IdentityOwner,
    pub connector_id: String,
    pub exact_issuer: String,
    pub app: IdentityAppBoundary,
    pub canonical_resource: Option<String>,
    pub subject_kind: ProviderSubjectKind,
}

/// Live inputs for [`FingerprintBoundary::from_authorized_state`].
#[derive(Clone, Debug, PartialEq)]
pub struct AuthorizedBoundary {
    pub tenant: TenantAccount,
    pub custody_project_id: String,
    pub owner: ConnectionOwner,
    pub connector_release: ConnectorReleaseRef,
    pub provider_app: ProviderAppRef,
    pub exact_issuer: String,
    pub canonical_resource: Option<String>,
    pub subject_kind: ProviderSubjectKind,
}

impl FingerprintBoundary {
    /// Builds the boundary from the attempt's live owner, release, app and
    /// resource state. Every field is checked against the custody project.
    pub fn from_authorized_state(input: AuthorizedBoundary) -> Result<Self, IdentityFrameError> {
        let AuthorizedBoundary {
            tenant,
            custody_project_id,
            owner,
            connector_release,
            provider_app,
            exact_issuer,
            canonical_resource,
            subject_kind,
        } = input;
        let owner = match owner.owner.as_ref() {
            Some(connection_owner::Owner::Project(project)) => IdentityOwner::Project(
                project
                    .project_id
                    .as_option()
                    .ok_or(IdentityFrameError::InvalidBoundary("owner project"))?
                    .value
                    .clone(),
            ),
            Some(connection_owner::Owner::Workspace(workspace)) => IdentityOwner::Workspace(
                workspace
                    .workspace
                    .as_option()
                    .ok_or(IdentityFrameError::InvalidBoundary("owner workspace"))?
                    .value
                    .clone(),
            ),
            Some(connection_owner::Owner::Person(person)) => IdentityOwner::Person(
                person
                    .principal_id
                    .as_option()
                    .ok_or(IdentityFrameError::InvalidBoundary("owner principal"))?
                    .value
                    .clone(),
            ),
            None => return Err(IdentityFrameError::InvalidBoundary("owner")),
        };
        if matches!(&owner, IdentityOwner::Project(project) if project != &custody_project_id) {
            return Err(IdentityFrameError::InvalidBoundary("owner project"));
        }
        let connector_id = connector_release
            .resource_parent
            .as_option()
            .and_then(|parent| parent.connector_id.as_option())
            .ok_or(IdentityFrameError::InvalidBoundary("connector release"))?
            .value
            .clone();
        let provider_app_id = provider_app
            .provider_app_id
            .as_option()
            .ok_or(IdentityFrameError::InvalidBoundary("provider app"))?
            .value
            .clone();
        let app = match provider_app
            .resource_parent
            .as_option()
            .and_then(|parent| parent.scope.as_ref())
        {
            Some(provider_app_parent::Scope::Platform(_)) => IdentityAppBoundary::Platform { provider_app_id },
            Some(provider_app_parent::Scope::Project(project)) => {
                let project_id = project
                    .project_id
                    .as_option()
                    .ok_or(IdentityFrameError::InvalidBoundary("provider app project"))?
                    .value
                    .clone();
                if project_id != custody_project_id {
                    return Err(IdentityFrameError::InvalidBoundary("provider app project"));
                }
                IdentityAppBoundary::Project {
                    project_id,
                    provider_app_id,
                }
            }
            None => return Err(IdentityFrameError::InvalidBoundary("provider app scope")),
        };
        let boundary = Self {
            tenant,
            custody_project_id,
            owner,
            connector_id,
            exact_issuer,
            app,
            canonical_resource,
            subject_kind,
        };
        boundary.validate()?;
        Ok(boundary)
    }

    pub fn validate(&self) -> Result<(), IdentityFrameError> {
        valid_boundary_text(&self.custody_project_id, "custody project")?;
        valid_boundary_text(self.owner.id(), "owner")?;
        valid_boundary_text(&self.connector_id, "connector")?;
        valid_boundary_text(&self.exact_issuer, "issuer")?;
        valid_boundary_text(self.app.provider_app_id(), "provider app")?;
        if let Some(project) = self.app.project_id() {
            valid_boundary_text(project, "provider app project")?;
        }
        if let Some(resource) = self.canonical_resource.as_deref() {
            valid_boundary_text(resource, "canonical resource")?;
        }
        if !matches!(
            self.subject_kind,
            ProviderSubjectKind::User
                | ProviderSubjectKind::App
                | ProviderSubjectKind::Bot
                | ProviderSubjectKind::Service
        ) {
            return Err(IdentityFrameError::InvalidSubjectKind);
        }
        Ok(())
    }
}

/// The exact identity tuple covered by the HMAC. Optional components retain
/// presence: `None` and an empty string are not interchangeable.
#[derive(Clone, Eq, PartialEq)]
pub struct ProviderIdentityTuple {
    account_id: String,
    subject_id: Option<String>,
    organization_id: Option<String>,
    workspace_id: Option<String>,
    installation_id: Option<String>,
}

impl ProviderIdentityTuple {
    pub fn new(
        account_id: impl Into<String>,
        subject_id: Option<String>,
        organization_id: Option<String>,
        workspace_id: Option<String>,
        installation_id: Option<String>,
    ) -> Result<Self, IdentityFrameError> {
        let tuple = Self {
            account_id: account_id.into(),
            subject_id,
            organization_id,
            workspace_id,
            installation_id,
        };
        tuple.validate()?;
        Ok(tuple)
    }

    pub fn from_probe(input: &ProviderAccountIdentityInput) -> Result<Self, IdentityFrameError> {
        let account_id = required_component(input.account_id.as_option(), "account id")?;
        Self::new(
            account_id,
            optional_component(input.subject_id.as_option())?,
            optional_component(input.organization_id.as_option())?,
            optional_component(input.workspace_id.as_option())?,
            optional_component(input.installation_id.as_option())?,
        )
    }

    pub fn account_id(&self) -> &str {
        &self.account_id
    }

    pub fn subject_id(&self) -> Option<&str> {
        self.subject_id.as_deref()
    }

    pub fn organization_id(&self) -> Option<&str> {
        self.organization_id.as_deref()
    }

    pub fn workspace_id(&self) -> Option<&str> {
        self.workspace_id.as_deref()
    }

    pub fn installation_id(&self) -> Option<&str> {
        self.installation_id.as_deref()
    }

    pub fn requirements(&self) -> IdentityComponentRequirements {
        IdentityComponentRequirements {
            subject_id: self.subject_id.is_some(),
            organization_id: self.organization_id.is_some(),
            workspace_id: self.workspace_id.is_some(),
            installation_id: self.installation_id.is_some(),
        }
    }

    pub fn validate(&self) -> Result<(), IdentityFrameError> {
        valid_component(&self.account_id, "account id")?;
        for (value, name) in [
            (&self.subject_id, "subject id"),
            (&self.organization_id, "organization id"),
            (&self.workspace_id, "workspace id"),
            (&self.installation_id, "installation id"),
        ] {
            if let Some(value) = value {
                valid_component(value, name)?;
            }
        }
        Ok(())
    }
}

impl fmt::Debug for ProviderIdentityTuple {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderIdentityTuple")
            .field("account_id", &"<redacted>")
            .field("subject_id", &self.subject_id.as_ref().map(|_| "<redacted>"))
            .field("organization_id", &self.organization_id.as_ref().map(|_| "<redacted>"))
            .field("workspace_id", &self.workspace_id.as_ref().map(|_| "<redacted>"))
            .field("installation_id", &self.installation_id.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// The optional identity fields a reviewed probe declares it will return.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct IdentityComponentRequirements {
    pub subject_id: bool,
    pub organization_id: bool,
    pub workspace_id: bool,
    pub installation_id: bool,
}

impl IdentityComponentRequirements {
    pub fn validate(self, identity: &ProviderIdentityTuple) -> Result<(), IdentityFrameError> {
        let present = identity.requirements();
        if self != present {
            return Err(IdentityFrameError::UndeclaredIdentityComponent);
        }
        Ok(())
    }
}

/// One generation's frame input before HMAC.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FingerprintInput {
    pub lookup_generation: u32,
    pub boundary: FingerprintBoundary,
    pub identity: ProviderIdentityTuple,
}

impl FingerprintInput {
    pub fn new(
        lookup_generation: u32,
        boundary: FingerprintBoundary,
        identity: ProviderIdentityTuple,
    ) -> Result<Self, IdentityFrameError> {
        if lookup_generation == 0 {
            return Err(IdentityFrameError::InvalidGeneration);
        }
        boundary.validate()?;
        identity.validate()?;
        Ok(Self {
            lookup_generation,
            boundary,
            identity,
        })
    }

    /// Encodes the exact `trogon/account-identity/v1` framing. The function
    /// intentionally uses length prefixes rather than separators so component
    /// boundaries cannot collide.
    pub fn frame(&self) -> Result<Vec<u8>, IdentityFrameError> {
        self.boundary.validate()?;
        self.identity.validate()?;
        frame_with_tenant_key(
            self.lookup_generation,
            self.boundary.tenant.as_str(),
            &self.boundary.custody_project_id,
            &self.boundary.owner,
            &self.boundary.connector_id,
            &self.boundary.exact_issuer,
            &self.boundary.app,
            self.boundary.canonical_resource.as_deref(),
            self.boundary.subject_kind,
            &self.identity,
        )
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn frame_with_tenant_key(
    generation: u32,
    tenant: &str,
    custody_project_id: &str,
    owner: &IdentityOwner,
    connector_id: &str,
    exact_issuer: &str,
    app: &IdentityAppBoundary,
    canonical_resource: Option<&str>,
    subject_kind: ProviderSubjectKind,
    identity: &ProviderIdentityTuple,
) -> Result<Vec<u8>, IdentityFrameError> {
    if generation == 0 {
        return Err(IdentityFrameError::InvalidGeneration);
    }
    valid_boundary_text(tenant, "tenant")?;
    valid_boundary_text(custody_project_id, "custody project")?;
    valid_boundary_text(owner.id(), "owner")?;
    valid_boundary_text(connector_id, "connector")?;
    valid_boundary_text(exact_issuer, "issuer")?;
    valid_boundary_text(app.provider_app_id(), "provider app")?;
    if let Some(project) = app.project_id() {
        valid_boundary_text(project, "provider app project")?;
    }
    if let Some(resource) = canonical_resource {
        valid_boundary_text(resource, "canonical resource")?;
    }
    if !matches!(
        subject_kind,
        ProviderSubjectKind::User | ProviderSubjectKind::App | ProviderSubjectKind::Bot | ProviderSubjectKind::Service
    ) {
        return Err(IdentityFrameError::InvalidSubjectKind);
    }
    identity.validate()?;
    let mut frame = Vec::new();
    put_component(&mut frame, FINGERPRINT_DOMAIN)?;
    frame.extend_from_slice(&generation.to_be_bytes());
    put_component(&mut frame, tenant.as_bytes())?;
    put_component(&mut frame, custody_project_id.as_bytes())?;
    frame.push(owner.tag());
    put_component(&mut frame, owner.id().as_bytes())?;
    put_component(&mut frame, connector_id.as_bytes())?;
    put_component(&mut frame, exact_issuer.as_bytes())?;
    frame.push(app.tag());
    put_optional(&mut frame, app.project_id().map(str::as_bytes))?;
    put_component(&mut frame, app.provider_app_id().as_bytes())?;
    put_optional(&mut frame, canonical_resource.map(str::as_bytes))?;
    frame.push(u8::try_from(subject_kind.to_i32()).map_err(|_| IdentityFrameError::InvalidSubjectKind)?);
    put_component(&mut frame, identity.account_id.as_bytes())?;
    put_optional(&mut frame, identity.subject_id.as_deref().map(str::as_bytes))?;
    put_optional(&mut frame, identity.organization_id.as_deref().map(str::as_bytes))?;
    put_optional(&mut frame, identity.workspace_id.as_deref().map(str::as_bytes))?;
    put_optional(&mut frame, identity.installation_id.as_deref().map(str::as_bytes))?;
    Ok(frame)
}

/// Builds the public provider account value, omitting personal ids for USER
/// subjects as required by `ProviderAccount`'s own contract.
pub fn provider_account(
    subject_kind: ProviderSubjectKind,
    fingerprint: ProviderAccountFingerprint,
    identity: &ProviderIdentityTuple,
) -> Result<ProviderAccount, IdentityFrameError> {
    if !matches!(
        subject_kind,
        ProviderSubjectKind::User | ProviderSubjectKind::App | ProviderSubjectKind::Bot | ProviderSubjectKind::Service
    ) {
        return Err(IdentityFrameError::InvalidSubjectKind);
    }
    let (account_id, organization_id, workspace_id, installation_id) = match subject_kind {
        ProviderSubjectKind::User => (None, None, None, None),
        _ => (
            Some(identity.account_id.clone()),
            identity.organization_id.clone(),
            identity.workspace_id.clone(),
            identity.installation_id.clone(),
        ),
    };
    Ok(ProviderAccount {
        subject_kind: subject_kind.into(),
        fingerprint: fingerprint.into(),
        account_id,
        organization_id,
        workspace_id,
        installation_id,
    })
}

/// The canonical claim id is `g<generation>_<unpadded base64url HMAC>`.
pub fn claim_id(generation: u32, value: &[u8; 32]) -> Result<String, IdentityFrameError> {
    if generation == 0 {
        return Err(IdentityFrameError::InvalidGeneration);
    }
    Ok(format!("g{generation}_{}", URL_SAFE_NO_PAD.encode(value)))
}

pub(crate) fn put_component(target: &mut Vec<u8>, value: &[u8]) -> Result<(), IdentityFrameError> {
    let len = u32::try_from(value.len()).map_err(|_| IdentityFrameError::ComponentTooLong)?;
    target.extend_from_slice(&len.to_be_bytes());
    target.extend_from_slice(value);
    Ok(())
}

fn put_optional(target: &mut Vec<u8>, value: Option<&[u8]>) -> Result<(), IdentityFrameError> {
    match value {
        Some(value) => {
            target.push(1);
            put_component(target, value)
        }
        None => {
            target.push(0);
            Ok(())
        }
    }
}

fn required_component(
    value: Option<&ProviderIdentityComponent>,
    name: &'static str,
) -> Result<String, IdentityFrameError> {
    value
        .map(|component| component.value.clone())
        .ok_or(IdentityFrameError::MissingComponent(name))
}

fn optional_component(value: Option<&ProviderIdentityComponent>) -> Result<Option<String>, IdentityFrameError> {
    Ok(value.map(|component| component.value.clone()))
}

fn valid_component(value: &str, name: &'static str) -> Result<(), IdentityFrameError> {
    if value.is_empty()
        || value.chars().count() > MAX_IDENTITY_COMPONENT_CHARS
        || value.len() > MAX_IDENTITY_COMPONENT_BYTES
        || value.chars().any(char::is_control)
    {
        return Err(IdentityFrameError::InvalidComponent(name));
    }
    Ok(())
}

fn valid_boundary_text(value: &str, name: &'static str) -> Result<(), IdentityFrameError> {
    if value.is_empty() || value.chars().any(char::is_control) {
        return Err(IdentityFrameError::InvalidBoundary(name));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum IdentityFrameError {
    #[error("identity lookup generation is invalid")]
    InvalidGeneration,
    #[error("identity subject kind is invalid")]
    InvalidSubjectKind,
    #[error("identity boundary is invalid: {0}")]
    InvalidBoundary(&'static str),
    #[error("identity component is missing: {0}")]
    MissingComponent(&'static str),
    #[error("identity component is invalid: {0}")]
    InvalidComponent(&'static str),
    #[error("probe returned an identity component it did not declare")]
    UndeclaredIdentityComponent,
    #[error("identity component is too long")]
    ComponentTooLong,
}
use buffa::Enumeration as _;

mod constants;
pub(crate) use constants::FINGERPRINT_DOMAIN;
pub(crate) use constants::MAX_IDENTITY_COMPONENT_BYTES;
pub(crate) use constants::MAX_IDENTITY_COMPONENT_CHARS;
