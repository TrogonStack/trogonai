//! Management-edge sealing for protected static credential submission.
//!
//! The edge authenticates the operator through `AdminContext`, checks live
//! project administration through `AdminAuthorizer`, resolves the tenant
//! account to its hierarchy node, proves its sender xkey is registered, and
//! seals one `StaticCredentialSubmission` to the custody public-key pin. The
//! inner action is cloned from the exact outer intent, so custody can compare
//! the complete decoded intent with the outer request.
//!
//! This module does not register the protected transport, persist ciphertext,
//! or implement custody storage. Its sealed wrappers redact ciphertext from
//! `Debug` and zeroize it on drop. Basic material has a reviewed wire form,
//! but this adapter does not claim a durable Basic storage layout.

mod custody_xkey_pin;
mod management_edge_xkey;
mod sealed_static_provision;
mod sealed_static_replacement;
mod static_credential_material;
mod tenant_node_resolver;

use std::error::Error;

pub use custody_xkey_pin::{CustodyXkeyPin, CustodyXkeyPinError};
pub use management_edge_xkey::{ManagementEdgeXkey, ManagementEdgeXkeyError};
pub use sealed_static_provision::SealedStaticProvision;
pub use sealed_static_replacement::SealedStaticReplacement;
pub use static_credential_material::{
    MAX_BASIC_PASSWORD_BYTES, MAX_BASIC_USERNAME_BYTES, MAX_STATIC_API_KEY_BYTES, StaticCredentialMaterial,
    StaticCredentialMaterialError,
};
pub use tenant_node_resolver::StaticSubmissionTenantDirectory;

pub use crate::authorization_attempts::callback_gateway::{StaticXkeyRegistration, XkeyRegistration};

use buffa::Message as _;
use trogonai_proto::connections::control::v1alpha1 as control_v1;
use trogonai_proto::connections::resources::v1alpha1 as resources_v1;
use trogonai_proto::connections::types::v1alpha1 as types;
use trogonai_proto::hierarchy::v1alpha1::NodeId;
use trogonai_proto::secrets::broker::material::v1alpha1 as material_v1;
use trogonai_proto::secrets::broker::v1alpha1::{BasicCredential, StaticCredentialKind};
use uuid::Uuid;
use zeroize::{Zeroize as _, Zeroizing};

use crate::admin::{AdminAction, AdminAuthorizer, AdminContext, AdminError, AdminNamespace, AdminParent};

/// Maximum ciphertext accepted by either static-submission request.
pub const MAX_SEALED_STATIC_SUBMISSION_BYTES: usize = 96 * 1024;
/// Maximum encoded typed intent accepted by the custody static-control wire.
pub const MAX_STATIC_SUBMISSION_INTENT_BYTES: u32 = 16 * 1024;

/// Embeddable management-edge sealer for protected static submissions.
pub struct StaticSubmissionSealer<A, R, T> {
    authorizer: A,
    sender: ManagementEdgeXkey,
    custody_pin: CustodyXkeyPin,
    registration: R,
    tenants: T,
}

impl<A, R, T> StaticSubmissionSealer<A, R, T> {
    /// Composes the sealer from live operator authorization, the registered
    /// edge key, the authoritative custody pin, sender registration, and the
    /// authoritative tenant account to hierarchy-node directory.
    pub const fn new(
        authorizer: A,
        sender: ManagementEdgeXkey,
        custody_pin: CustodyXkeyPin,
        registration: R,
        tenants: T,
    ) -> Self {
        Self {
            authorizer,
            sender,
            custody_pin,
            registration,
            tenants,
        }
    }
}

impl<A, R, T> StaticSubmissionSealer<A, R, T>
where
    A: AdminAuthorizer + Send + Sync,
    R: XkeyRegistration + Send + Sync,
    T: StaticSubmissionTenantDirectory + Send + Sync,
{
    /// Seals one API-key or Basic provisioning submission.
    ///
    /// `intent` is cloned without change into the inner submission and the
    /// outer request. Any mutation after sealing therefore fails custody's
    /// exact outer/inner comparison.
    pub async fn seal_provision(
        &self,
        context: &AdminContext,
        intent: &material_v1::ProvisionStaticConnectionIntent,
        material: StaticCredentialMaterial<'_>,
    ) -> Result<SealedStaticProvision, StaticSubmissionSealError> {
        let (_, operator) = authenticated_identity(context)?;
        let parent = provision_parent(intent)?;
        self.authorize(context, AdminAction::CreateApp, parent)?;
        validate_provision_intent(intent)?;
        material.validate().map_err(StaticSubmissionValidationError::from)?;
        let kind = static_kind(intent)?;
        require_material_for_kind(kind, &material)?;

        self.require_registered_sender().await?;
        let tenant_node = self.resolve_tenant_node(context).await?;
        self.authorize(context, AdminAction::CreateApp, parent)?;

        let action = material_v1::static_credential_submission::Action::Provision(Box::new(intent.clone()));
        let ciphertext = self.seal(&tenant_node, operator, action, material)?;
        Ok(SealedStaticProvision {
            intent: intent.clone(),
            ciphertext,
        })
    }

    /// Seals one API-key or Basic replacement submission.
    ///
    /// The replacement action has no kind field. Custody must recover the
    /// exact Connection and compare its current method to the sealed material;
    /// this adapter never infers a storage layout.
    pub async fn seal_replacement(
        &self,
        context: &AdminContext,
        intent: &material_v1::ReplaceStaticCredentialIntent,
        material: StaticCredentialMaterial<'_>,
    ) -> Result<SealedStaticReplacement, StaticSubmissionSealError> {
        let (_, operator) = authenticated_identity(context)?;
        let parent = replacement_parent(intent)?;
        self.authorize(context, AdminAction::UpdateApp, parent)?;
        validate_replacement_intent(intent)?;
        material.validate().map_err(StaticSubmissionValidationError::from)?;

        self.require_registered_sender().await?;
        let tenant_node = self.resolve_tenant_node(context).await?;
        self.authorize(context, AdminAction::UpdateApp, parent)?;

        let action = material_v1::static_credential_submission::Action::Replace(Box::new(intent.clone()));
        let ciphertext = self.seal(&tenant_node, operator, action, material)?;
        Ok(SealedStaticReplacement {
            intent: intent.clone(),
            ciphertext,
        })
    }

    fn authorize(
        &self,
        context: &AdminContext,
        action: AdminAction,
        parent: &types::ProjectResourceParent,
    ) -> Result<(), StaticSubmissionSealError> {
        let parent = types::ProviderAppParent {
            scope: Some(types::provider_app_parent::Scope::Project(Box::new(parent.clone()))),
        };
        self.authorizer
            .authorize(context, action, &AdminParent::App(parent))
            .map_err(StaticSubmissionSealError::Authorization)
    }

    async fn require_registered_sender(&self) -> Result<(), StaticSubmissionSealError> {
        self.registration
            .require_registered(&self.sender.public_key())
            .await
            .map_err(|error| StaticSubmissionSealError::SenderRegistration(Box::new(error)))
    }

    async fn resolve_tenant_node(&self, context: &AdminContext) -> Result<NodeId, StaticSubmissionSealError> {
        let (tenant, _) = authenticated_identity(context)?;
        let node = self
            .tenants
            .tenant_node(tenant)
            .await
            .map_err(|error| StaticSubmissionSealError::TenantDirectory(Box::new(error)))?;
        if node.value.is_empty()
            || node
                .value
                .chars()
                .any(|character| character.is_whitespace() || character.is_control())
        {
            return Err(StaticSubmissionValidationError::InvalidTenantNode.into());
        }
        Ok(node)
    }

    fn seal(
        &self,
        tenant_node: &NodeId,
        operator: &str,
        action: material_v1::static_credential_submission::Action,
        material: StaticCredentialMaterial<'_>,
    ) -> Result<Zeroizing<Vec<u8>>, StaticSubmissionSealError> {
        let mut submission = material_v1::StaticCredentialSubmission {
            tenant_id: tenant_node.clone().into(),
            operator_id: types::PrincipalId {
                value: operator.to_owned(),
            }
            .into(),
            action: Some(action),
            material: Some(match material {
                StaticCredentialMaterial::ApiKey(bytes) => {
                    material_v1::static_credential_submission::Material::ApiKey(bytes.to_vec())
                }
                StaticCredentialMaterial::Basic { username, password } => {
                    material_v1::static_credential_submission::Material::Basic(Box::new(BasicCredential {
                        username: username.to_vec(),
                        password: password.to_vec(),
                    }))
                }
            }),
        };
        let plaintext = Zeroizing::new(submission.encode_to_vec());
        zeroize_submission_material(&mut submission);
        if plaintext.len() > MAX_SEALED_STATIC_SUBMISSION_BYTES {
            return Err(StaticSubmissionSealError::CiphertextTooLarge);
        }

        let ciphertext = Zeroizing::new(
            self.sender
                .seal(plaintext.as_slice(), &self.custody_pin)
                .map_err(StaticSubmissionSealError::Sender)?,
        );
        if ciphertext.is_empty() || ciphertext.len() > MAX_SEALED_STATIC_SUBMISSION_BYTES {
            return Err(StaticSubmissionSealError::CiphertextTooLarge);
        }
        Ok(ciphertext)
    }
}

fn authenticated_identity(context: &AdminContext) -> Result<(&str, &str), StaticSubmissionSealError> {
    let AdminNamespace::Tenant(tenant) = &context.namespace else {
        return Err(StaticSubmissionValidationError::TenantRequired.into());
    };
    if tenant.is_empty() || tenant.chars().any(char::is_control) {
        return Err(StaticSubmissionValidationError::InvalidTenant.into());
    }
    if context.principal.is_empty() || context.principal.chars().any(char::is_control) {
        return Err(StaticSubmissionValidationError::InvalidOperator.into());
    }
    Ok((tenant, &context.principal))
}

fn provision_parent(
    intent: &material_v1::ProvisionStaticConnectionIntent,
) -> Result<&types::ProjectResourceParent, StaticSubmissionSealError> {
    let parent = intent
        .parent
        .as_option()
        .ok_or(StaticSubmissionValidationError::ParentRequired)?;
    validate_project_parent(parent)?;
    Ok(parent)
}

fn replacement_parent(
    intent: &material_v1::ReplaceStaticCredentialIntent,
) -> Result<&types::ProjectResourceParent, StaticSubmissionSealError> {
    let parent = intent
        .resource
        .as_option()
        .and_then(|resource| resource.resource_parent.as_option())
        .ok_or(StaticSubmissionValidationError::ParentRequired)?;
    validate_project_parent(parent)?;
    Ok(parent)
}

fn validate_project_parent(parent: &types::ProjectResourceParent) -> Result<(), StaticSubmissionValidationError> {
    if parent.project_id.as_option().is_some_and(|id| !id.value.is_empty()) {
        Ok(())
    } else {
        Err(StaticSubmissionValidationError::ProjectRequired)
    }
}

fn validate_provision_intent(
    intent: &material_v1::ProvisionStaticConnectionIntent,
) -> Result<(), StaticSubmissionValidationError> {
    let mutation = intent
        .mutation
        .as_option()
        .ok_or(StaticSubmissionValidationError::MutationRequired)?;
    validate_mutation(mutation)?;
    if mutation.expected_revision.is_some() {
        return Err(StaticSubmissionValidationError::UnexpectedExpectedRevision);
    }
    let release = intent
        .connector_release
        .as_option()
        .ok_or(StaticSubmissionValidationError::ConnectorReleaseRequired)?;
    if release.release_id.as_option().is_none_or(|id| id.value.is_empty())
        || release
            .resource_parent
            .as_option()
            .and_then(|parent| parent.connector_id.as_option())
            .is_none_or(|id| id.value.is_empty())
        || release
            .definition_digest
            .as_option()
            .is_none_or(|digest| digest.algorithm != "sha256" || digest.value.len() != 32)
    {
        return Err(StaticSubmissionValidationError::InvalidConnectorRelease);
    }
    static_kind(intent)?;
    validate_intent_size(intent)
}

fn validate_replacement_intent(
    intent: &material_v1::ReplaceStaticCredentialIntent,
) -> Result<(), StaticSubmissionValidationError> {
    let resource = intent
        .resource
        .as_option()
        .ok_or(StaticSubmissionValidationError::ResourceRequired)?;
    validate_connection_resource(resource)?;
    let mutation = intent
        .mutation
        .as_option()
        .ok_or(StaticSubmissionValidationError::MutationRequired)?;
    validate_mutation(mutation)?;
    match mutation.expected_revision {
        Some(revision) if revision > 0 => validate_intent_size(intent),
        Some(_) => Err(StaticSubmissionValidationError::InvalidExpectedRevision),
        None => Err(StaticSubmissionValidationError::ExpectedRevisionRequired),
    }
}

fn validate_intent_size<T: buffa::Message>(intent: &T) -> Result<(), StaticSubmissionValidationError> {
    let encoded = intent.encoded_len();
    if encoded == 0 || encoded > MAX_STATIC_SUBMISSION_INTENT_BYTES {
        Err(StaticSubmissionValidationError::IntentTooLarge)
    } else {
        Ok(())
    }
}

fn validate_connection_resource(
    resource: &resources_v1::ConnectionResourceName,
) -> Result<(), StaticSubmissionValidationError> {
    let parent = resource
        .resource_parent
        .as_option()
        .ok_or(StaticSubmissionValidationError::ParentRequired)?;
    validate_project_parent(parent)?;
    if resource.connection_id.as_option().is_none_or(|id| id.value.is_empty()) {
        return Err(StaticSubmissionValidationError::ConnectionRequired);
    }
    Ok(())
}

fn validate_mutation(mutation: &control_v1::ControlMutation) -> Result<(), StaticSubmissionValidationError> {
    let request_id = mutation
        .request_id
        .as_option()
        .map(|id| id.value.as_str())
        .ok_or(StaticSubmissionValidationError::RequestIdRequired)?;
    let parsed = Uuid::parse_str(request_id).map_err(|_| StaticSubmissionValidationError::InvalidRequestId)?;
    if parsed.get_version_num() != 4 || parsed.hyphenated().to_string() != request_id {
        return Err(StaticSubmissionValidationError::InvalidRequestId);
    }
    let issued_at = mutation
        .issued_at
        .as_option()
        .ok_or(StaticSubmissionValidationError::IssuedAtRequired)?;
    if issued_at.seconds <= 0 || !(0..1_000_000_000).contains(&issued_at.nanos) {
        return Err(StaticSubmissionValidationError::InvalidIssuedAt);
    }
    Ok(())
}

fn static_kind(
    intent: &material_v1::ProvisionStaticConnectionIntent,
) -> Result<StaticCredentialKind, StaticSubmissionValidationError> {
    match intent.kind.as_known() {
        Some(StaticCredentialKind::ApiKey) => Ok(StaticCredentialKind::ApiKey),
        Some(StaticCredentialKind::Basic) => Ok(StaticCredentialKind::Basic),
        _ => Err(StaticSubmissionValidationError::UnsupportedCredentialKind),
    }
}

fn require_material_for_kind(
    kind: StaticCredentialKind,
    material: &StaticCredentialMaterial<'_>,
) -> Result<(), StaticSubmissionValidationError> {
    match (kind, material) {
        (StaticCredentialKind::ApiKey, StaticCredentialMaterial::ApiKey(_))
        | (StaticCredentialKind::Basic, StaticCredentialMaterial::Basic { .. }) => Ok(()),
        _ => Err(StaticSubmissionValidationError::MaterialKindMismatch),
    }
}

fn zeroize_submission_material(submission: &mut material_v1::StaticCredentialSubmission) {
    if let Some(material) = submission.material.as_mut() {
        match material {
            material_v1::static_credential_submission::Material::ApiKey(bytes) => bytes.zeroize(),
            material_v1::static_credential_submission::Material::Basic(basic) => {
                basic.username.zeroize();
                basic.password.zeroize();
            }
        }
    }
}

/// A malformed intent, unauthenticated context, or unsupported material.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum StaticSubmissionValidationError {
    /// Static submission requires tenant-scoped authentication.
    #[error("static submission requires a tenant")]
    TenantRequired,
    /// The authenticated tenant id is empty or malformed.
    #[error("authenticated tenant is invalid")]
    InvalidTenant,
    /// The authoritative tenant directory returned an invalid hierarchy node.
    #[error("authenticated tenant hierarchy node is invalid")]
    InvalidTenantNode,
    /// The authenticated operator id is empty or malformed.
    #[error("authenticated operator is invalid")]
    InvalidOperator,
    /// The action has no project parent.
    #[error("project parent is required")]
    ParentRequired,
    /// The project parent has no project id.
    #[error("project id is required")]
    ProjectRequired,
    /// The replacement target is missing.
    #[error("connection resource is required")]
    ResourceRequired,
    /// The replacement target has no connection id.
    #[error("connection id is required")]
    ConnectionRequired,
    /// The action has no control mutation.
    #[error("control mutation is required")]
    MutationRequired,
    /// The control mutation has no request id.
    #[error("control request id is required")]
    RequestIdRequired,
    /// The request id is not a lowercase UUIDv4.
    #[error("control request id is invalid")]
    InvalidRequestId,
    /// The control mutation has no issuance time.
    #[error("control issuance time is required")]
    IssuedAtRequired,
    /// The issuance time is outside the protobuf timestamp contract.
    #[error("control issuance time is invalid")]
    InvalidIssuedAt,
    /// Provisioning must create a new connection.
    #[error("static provisioning cannot carry an expected revision")]
    UnexpectedExpectedRevision,
    /// Replacement requires an observed revision.
    #[error("static replacement requires an expected revision")]
    ExpectedRevisionRequired,
    /// The observed revision must be greater than zero.
    #[error("static replacement expected revision is invalid")]
    InvalidExpectedRevision,
    /// Provisioning requires a pinned connector release.
    #[error("connector release is required")]
    ConnectorReleaseRequired,
    /// The release id, parent, or SHA-256 digest is malformed.
    #[error("connector release is invalid")]
    InvalidConnectorRelease,
    /// The typed intent exceeds custody's 16 KiB bound.
    #[error("static submission intent exceeds 16 KiB")]
    IntentTooLarge,
    /// The static method is not API key or Basic.
    #[error("static credential kind is unsupported")]
    UnsupportedCredentialKind,
    /// Provisioning kind and supplied material differ.
    #[error("static credential kind does not match the supplied material")]
    MaterialKindMismatch,
    /// Material violates the reviewed wire bounds.
    #[error(transparent)]
    Material(#[from] StaticCredentialMaterialError),
}

/// The management edge could not seal a static submission.
#[derive(Debug, thiserror::Error)]
pub enum StaticSubmissionSealError {
    /// The intent, authenticated identity, or material is invalid.
    #[error(transparent)]
    Validation(#[from] StaticSubmissionValidationError),
    /// Live project authorization denied or could not be evaluated.
    #[error("static onboarding authorization failed: {0}")]
    Authorization(#[source] AdminError),
    /// The sender registration source refused or could not be consulted.
    #[error("management-edge xkey registration failed")]
    SenderRegistration(#[source] Box<dyn Error + Send + Sync>),
    /// The tenant account could not be resolved to a hierarchy node.
    #[error("tenant directory lookup failed")]
    TenantDirectory(#[source] Box<dyn Error + Send + Sync>),
    /// The registered sender could not produce an xkey box.
    #[error(transparent)]
    Sender(#[from] ManagementEdgeXkeyError),
    /// The ciphertext would exceed the protected endpoint's 96 KiB bound.
    #[error("sealed static submission exceeds 96 KiB")]
    CiphertextTooLarge,
}

#[cfg(test)]
mod tests;
