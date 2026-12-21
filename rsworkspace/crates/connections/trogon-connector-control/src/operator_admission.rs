//! Subject-bound admission and live authority evaluation for Connector control.
//!
//! [ADR 0081](../../../../../docs/adr/0081-nats-tls-by-default-and-operator-mode-admission.md)
//! makes the NATS account the tenant boundary and
//! [ADR 0082](../../../../../docs/adr/0082-bus-principal-from-subject-and-edge-proof-of-possession.md)
//! makes the delivered subject the only source of the caller's principal. The
//! transport exposes only `RequestMetadata { subject, reply }`, so this module
//! never reads identity from headers, payloads or reply subjects.
//!
//! The adapter parses `{tenant}.{prefix}.{kind}.{id}.{service}.{method}` (the
//! tenant token is configurable), derives the principal with
//! `SubjectPrincipal`, and asks a [`ControlAuthority`] for the live facts that
//! decide admission and each action. Missing, inconsistent, stale or
//! unavailable facts deny. A `service` principal is not a human operator and is
//! refused rather than promoted into an operator identity.
//!
//! The repository has no production tenant, principal, project or role reader
//! for Connector control yet. [`TenantReader`], [`PrincipalReader`],
//! [`ProjectReader`] and [`RoleReader`] are the authoritative source seams a
//! deployment must implement, and [`LiveControlAuthority`] composes them into
//! the admission and action facts. There is deliberately no permissive
//! fallback implementation.

use std::collections::BTreeSet;
use std::sync::Arc;

use buffa::Enumeration as _;
use grpc_nats_micro::{RequestMetadata, ServiceFault};
use trogon_identity_types::{PrincipalId, PrincipalKind, SubjectPrincipal, SubjectPrincipalError};
use trogon_nats::{DottedNatsToken, NatsToken, SubjectTokenViolationError};
use trogonai_proto::connections::types::v1alpha1 as types;
use trogonai_proto::google::rpc::{Code, Status};

use crate::admin::{AdminAction, AdminAuthorizer, AdminContext, AdminError, AdminNamespace, AdminParent};
use crate::authorization_attempts::{ConsentAction, ConsentContext, ConsentError};
use crate::connection_control::{ConnectionAction, ConnectionAuthority, ConnectionAuthorizer, ConnectionControlError};
use crate::transport::RequestAuthenticator;

use self::constants::{
    CONNECTION_CONTROL_METHODS, CONNECTION_CONTROL_SERVICE, PROVIDER_CONFIGURATION_METHODS,
    PROVIDER_CONFIGURATION_SERVICE,
};

/// The Connector control service a subject addresses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlService {
    /// Catalog and ProviderApp administration.
    ProviderConfiguration,
    /// Product consent and disconnect workflows.
    ConnectionControl,
}

impl ControlService {
    fn parse(token: &str) -> Option<Self> {
        match token {
            PROVIDER_CONFIGURATION_SERVICE => Some(Self::ProviderConfiguration),
            CONNECTION_CONTROL_SERVICE => Some(Self::ConnectionControl),
            _ => None,
        }
    }

    /// Returns the NATS service token.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ProviderConfiguration => PROVIDER_CONFIGURATION_SERVICE,
            Self::ConnectionControl => CONNECTION_CONTROL_SERVICE,
        }
    }

    fn allows_method(self, method: &str) -> bool {
        let methods = match self {
            Self::ProviderConfiguration => PROVIDER_CONFIGURATION_METHODS,
            Self::ConnectionControl => CONNECTION_CONTROL_METHODS,
        };
        methods.contains(&method)
    }
}

/// How the tenant position of a control subject is bound.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TenantBinding {
    /// The subject has no tenant token. The caller is platform-scoped and can
    /// only reach platform authority.
    Platform,
    /// The first subject token is the tenant. It must match live tenant facts.
    Subject,
    /// The subject has no tenant token and the deployment serves exactly this
    /// tenant. This is for single-tenant fixtures, not shared production.
    Fixed(String),
}

/// Why an admission configuration is invalid.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum OperatorAdmissionConfigError {
    /// The configured subject prefix is not a valid NATS token sequence.
    #[error("invalid connector control subject prefix: {0}")]
    Prefix(SubjectTokenViolationError),
    /// The configured fixed tenant is not a valid NATS token.
    #[error("invalid connector control tenant: {0}")]
    Tenant(SubjectTokenViolationError),
}

/// The caller derived from the subject of one admitted delivery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubjectCaller {
    tenant: Option<String>,
    principal: SubjectPrincipal,
}

impl SubjectCaller {
    /// The tenant token, or `None` for a platform-scoped subject.
    pub fn tenant(&self) -> Option<&str> {
        self.tenant.as_deref()
    }

    /// The principal in subject form.
    pub const fn principal(&self) -> &SubjectPrincipal {
        &self.principal
    }

    /// The kind the subject names.
    pub const fn kind(&self) -> PrincipalKind {
        self.principal.kind()
    }

    /// The principal id a receiver derives from the subject.
    pub fn principal_id(&self) -> PrincipalId {
        self.principal.principal_id()
    }
}

/// Live tenant facts supplied by the authority/PDP adapter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TenantFact {
    /// Exact tenant identifier from the subject or configuration.
    pub id: String,
    /// Whether the tenant is currently live.
    pub active: bool,
}

/// Live principal facts supplied by the authority/PDP adapter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrincipalFact {
    /// Kind the authority knows for this principal.
    pub kind: PrincipalKind,
    /// Subject-form principal id, including the `~` digest form.
    pub id: String,
    /// `None` for a platform principal, otherwise the exact tenant.
    pub tenant: Option<String>,
    /// Whether the principal is currently live.
    pub active: bool,
}

/// The live facts admission needs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AdmissionFacts {
    /// Tenant facts. Required for tenant-bound subjects, absent for platform.
    pub tenant: Option<TenantFact>,
    /// Principal facts. Absence denies.
    pub principal: Option<PrincipalFact>,
}

/// A scoped authority grant.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum AuthorityGrant {
    /// May administer platform-scoped Connector resources.
    PlatformOperator,
    /// May publish and deprecate platform catalog releases.
    CatalogMaintainer,
    /// May administer a customer ProviderApp in this exact project.
    ProjectAdmin { tenant: String, project: String },
    /// May use this exact project for connection workflows.
    ProjectAccess { tenant: String, project: String },
}

/// Live project facts supplied by the authority/PDP adapter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectFact {
    /// Exact project id.
    pub id: String,
    /// Exact tenant that owns the project.
    pub tenant: String,
    /// Whether the project is currently live and usable.
    pub active: bool,
}

/// The live facts action authorization needs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AuthorityFacts {
    /// Re-checked admission facts. The principal and tenant must still be live.
    pub admission: AdmissionFacts,
    /// Grants the authority currently gives this principal.
    pub grants: BTreeSet<AuthorityGrant>,
    /// Project facts for a project-scoped parent.
    pub project: Option<ProjectFact>,
}

/// Why an authority source could not produce facts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AuthorityError {
    /// The authority refuses the request.
    #[error("authority denied the request")]
    Denied,
    /// The authority could not be consulted. Callers fail closed.
    #[error("authority facts are unavailable")]
    Unavailable,
}

/// Produces live admission facts for a subject-derived caller.
pub trait AdmissionAuthority: Send + Sync {
    /// Returns current facts. Implementations must not return stale facts as
    /// live; an unavailable or stale source returns [`AuthorityError`].
    fn admission_facts(&self, caller: &SubjectCaller) -> Result<AdmissionFacts, AuthorityError>;
}

/// Produces live action facts for one authorized control operation.
pub trait ActionAuthority: Send + Sync {
    /// Returns current facts for the exact context, action and parent.
    fn action_facts(
        &self,
        context: &AdminContext,
        action: AdminAction,
        parent: &AdminParent,
    ) -> Result<AuthorityFacts, AuthorityError>;
}

/// A source that supplies both admission and action facts.
pub trait ControlAuthority: AdmissionAuthority + ActionAuthority {}

impl<T> ControlAuthority for T where T: AdmissionAuthority + ActionAuthority {}

impl<T> AdmissionAuthority for Arc<T>
where
    T: AdmissionAuthority + ?Sized,
{
    fn admission_facts(&self, caller: &SubjectCaller) -> Result<AdmissionFacts, AuthorityError> {
        self.as_ref().admission_facts(caller)
    }
}

impl<T> ActionAuthority for Arc<T>
where
    T: ActionAuthority + ?Sized,
{
    fn action_facts(
        &self,
        context: &AdminContext,
        action: AdminAction,
        parent: &AdminParent,
    ) -> Result<AuthorityFacts, AuthorityError> {
        self.as_ref().action_facts(context, action, parent)
    }
}

/// Reads live tenant facts from the authoritative tenant source.
pub trait TenantReader: Send + Sync {
    /// Returns the current fact for the exact tenant id, or `None` when the
    /// tenant is unknown. Implementations must not serve stale facts as live.
    fn tenant(&self, tenant: &str) -> Result<Option<TenantFact>, AuthorityError>;
}

/// Reads live principal facts from the authoritative principal source.
pub trait PrincipalReader: Send + Sync {
    /// Returns the current fact for the exact subject-form principal id.
    fn principal(&self, principal: &str) -> Result<Option<PrincipalFact>, AuthorityError>;
}

/// Reads live project facts from the authoritative project source.
pub trait ProjectReader: Send + Sync {
    /// Returns the current fact for the exact tenant and project ids.
    fn project(&self, tenant: &str, project: &str) -> Result<Option<ProjectFact>, AuthorityError>;
}

/// Reads the current role grants for one exact control action and parent.
pub trait RoleReader: Send + Sync {
    /// Returns current grants. The caller re-reads this source for every
    /// action, so a withdrawn role cannot be reused from an earlier decision.
    fn grants(
        &self,
        context: &AdminContext,
        action: AdminAction,
        parent: &AdminParent,
    ) -> Result<BTreeSet<AuthorityGrant>, AuthorityError>;
}

impl<T> TenantReader for Arc<T>
where
    T: TenantReader + ?Sized,
{
    fn tenant(&self, tenant: &str) -> Result<Option<TenantFact>, AuthorityError> {
        self.as_ref().tenant(tenant)
    }
}

impl<T> PrincipalReader for Arc<T>
where
    T: PrincipalReader + ?Sized,
{
    fn principal(&self, principal: &str) -> Result<Option<PrincipalFact>, AuthorityError> {
        self.as_ref().principal(principal)
    }
}

impl<T> ProjectReader for Arc<T>
where
    T: ProjectReader + ?Sized,
{
    fn project(&self, tenant: &str, project: &str) -> Result<Option<ProjectFact>, AuthorityError> {
        self.as_ref().project(tenant, project)
    }
}

impl<T> RoleReader for Arc<T>
where
    T: RoleReader + ?Sized,
{
    fn grants(
        &self,
        context: &AdminContext,
        action: AdminAction,
        parent: &AdminParent,
    ) -> Result<BTreeSet<AuthorityGrant>, AuthorityError> {
        self.as_ref().grants(context, action, parent)
    }
}

/// Live Connector control authority composed from authoritative readers.
///
/// Admission re-reads the tenant and principal. Action authorization re-reads
/// the tenant, principal, project and roles in that order, and stops before
/// the next read as soon as the facts already deny. No fact or grant is
/// cached across calls, so a withdrawn role or changed owner cannot be reused.
///
/// The transport traits are synchronous, so a production reader must serve a
/// bounded-live snapshot and return [`AuthorityError::Unavailable`] when its
/// source is stale or unreachable. An asynchronous source belongs behind
/// that adapter, not behind a blocking call in the request path.
pub struct LiveControlAuthority<T, P, J, R> {
    tenant: TenantBinding,
    tenants: T,
    principals: P,
    projects: J,
    roles: R,
}

impl<T, P, J, R> LiveControlAuthority<T, P, J, R> {
    /// Builds an authority over the exact tenant, principal, project and role
    /// readers. `tenant` must match the binding used by `OperatorAdmission`.
    pub fn new(
        tenant: TenantBinding,
        tenants: T,
        principals: P,
        projects: J,
        roles: R,
    ) -> Result<Self, OperatorAdmissionConfigError> {
        if let TenantBinding::Fixed(value) = &tenant {
            NatsToken::new(value).map_err(OperatorAdmissionConfigError::Tenant)?;
        }
        Ok(Self {
            tenant,
            tenants,
            principals,
            projects,
            roles,
        })
    }
}

impl<T, P, J, R> OperatorAdmission<LiveControlAuthority<T, P, J, R>> {
    /// Builds subject-derived admission and live authorization from the
    /// authoritative readers in one step.
    pub fn from_readers(
        prefix: impl AsRef<str>,
        tenant: TenantBinding,
        tenants: T,
        principals: P,
        projects: J,
        roles: R,
    ) -> Result<Self, OperatorAdmissionConfigError> {
        let authority = LiveControlAuthority::new(tenant.clone(), tenants, principals, projects, roles)?;
        Self::new(prefix, tenant, authority)
    }
}

impl<T, P, J, R> LiveControlAuthority<T, P, J, R>
where
    T: TenantReader,
    P: PrincipalReader,
{
    fn admission_for(&self, caller: &SubjectCaller) -> Result<AdmissionFacts, AuthorityError> {
        let tenant = match &self.tenant {
            TenantBinding::Platform => None,
            TenantBinding::Subject => {
                let Some(id) = caller.tenant() else {
                    return Ok(AdmissionFacts::default());
                };
                let fact = self.tenants.tenant(id)?;
                if !fact.as_ref().is_some_and(|tenant| tenant.active && tenant.id == id) {
                    return Ok(AdmissionFacts {
                        tenant: fact,
                        principal: None,
                    });
                }
                fact
            }
            TenantBinding::Fixed(expected) => {
                let fact = self.tenants.tenant(expected)?;
                if !fact
                    .as_ref()
                    .is_some_and(|tenant| tenant.active && &tenant.id == expected)
                {
                    return Ok(AdmissionFacts {
                        tenant: fact,
                        principal: None,
                    });
                }
                fact
            }
        };
        let principal = self.principals.principal(caller.principal_id().as_str())?;
        Ok(AdmissionFacts { tenant, principal })
    }

    fn admission_for_context(&self, context: &AdminContext) -> Result<AdmissionFacts, AuthorityError> {
        match &context.namespace {
            AdminNamespace::Platform => Ok(AdmissionFacts {
                tenant: None,
                principal: self.principals.principal(&context.principal)?,
            }),
            AdminNamespace::Tenant(tenant) => {
                if tenant.is_empty() {
                    return Ok(AdmissionFacts::default());
                }
                let fact = self.tenants.tenant(tenant)?;
                if !fact
                    .as_ref()
                    .is_some_and(|candidate| candidate.active && &candidate.id == tenant)
                {
                    return Ok(AdmissionFacts {
                        tenant: fact,
                        principal: None,
                    });
                }
                let principal = self.principals.principal(&context.principal)?;
                Ok(AdmissionFacts {
                    tenant: fact,
                    principal,
                })
            }
        }
    }
}

impl<T, P, J, R> AdmissionAuthority for LiveControlAuthority<T, P, J, R>
where
    T: TenantReader,
    P: PrincipalReader,
    J: Send + Sync,
    R: Send + Sync,
{
    fn admission_facts(&self, caller: &SubjectCaller) -> Result<AdmissionFacts, AuthorityError> {
        self.admission_for(caller)
    }
}

impl<T, P, J, R> ActionAuthority for LiveControlAuthority<T, P, J, R>
where
    T: TenantReader,
    P: PrincipalReader,
    J: ProjectReader,
    R: RoleReader,
{
    fn action_facts(
        &self,
        context: &AdminContext,
        action: AdminAction,
        parent: &AdminParent,
    ) -> Result<AuthorityFacts, AuthorityError> {
        let admission = self.admission_for_context(context)?;
        if !live_admission(context, &admission) {
            return Ok(AuthorityFacts {
                admission,
                ..AuthorityFacts::default()
            });
        }
        let Some(scope) = parent_scope(context, action, parent) else {
            return Ok(AuthorityFacts {
                admission,
                ..AuthorityFacts::default()
            });
        };
        let project = match scope {
            ParentScope::Platform => None,
            ParentScope::Project { tenant, project } => {
                let fact = self.projects.project(&tenant, &project)?;
                if !fact
                    .as_ref()
                    .is_some_and(|candidate| candidate.active && candidate.tenant == tenant && candidate.id == project)
                {
                    return Ok(AuthorityFacts {
                        admission,
                        project: fact,
                        ..AuthorityFacts::default()
                    });
                }
                fact
            }
        };
        let grants = self.roles.grants(context, action, parent)?;
        Ok(AuthorityFacts {
            admission,
            grants,
            project,
        })
    }
}

pub(crate) enum ParentScope {
    Platform,
    Project { tenant: String, project: String },
}

fn live_admission(context: &AdminContext, facts: &AdmissionFacts) -> bool {
    let Some(principal) = facts.principal.as_ref() else {
        return false;
    };
    if !principal.active || principal.kind != PrincipalKind::Person || principal.id != context.principal {
        return false;
    }
    match &context.namespace {
        AdminNamespace::Platform => principal.tenant.is_none() && facts.tenant.is_none(),
        AdminNamespace::Tenant(tenant) => {
            facts
                .tenant
                .as_ref()
                .is_some_and(|fact| fact.active && &fact.id == tenant)
                && principal.tenant.as_deref() == Some(tenant.as_str())
        }
    }
}

pub(crate) fn parent_scope(context: &AdminContext, action: AdminAction, parent: &AdminParent) -> Option<ParentScope> {
    match parent {
        AdminParent::Catalog(parent) => {
            if !matches!(context.namespace, AdminNamespace::Platform) {
                return None;
            }
            let connector = parent
                .connector_id
                .as_option()
                .map(|id| id.value.as_str())
                .unwrap_or_default();
            if connector.is_empty()
                || !matches!(
                    action,
                    AdminAction::PublishRelease
                        | AdminAction::ReadRelease
                        | AdminAction::DeprecateRelease
                        | AdminAction::BlockRelease
                )
            {
                return None;
            }
            Some(ParentScope::Platform)
        }
        AdminParent::App(parent) => match parent.scope.as_ref()? {
            types::provider_app_parent::Scope::Platform(_) => {
                if !matches!(context.namespace, AdminNamespace::Platform)
                    || !matches!(
                        action,
                        AdminAction::CreateApp | AdminAction::UpdateApp | AdminAction::ReadApp
                    )
                {
                    return None;
                }
                Some(ParentScope::Platform)
            }
            types::provider_app_parent::Scope::Project(project) => {
                let AdminNamespace::Tenant(tenant) = &context.namespace else {
                    return None;
                };
                let project = project
                    .project_id
                    .as_option()
                    .map(|id| id.value.as_str())
                    .filter(|id| !id.is_empty())?;
                if !matches!(
                    action,
                    AdminAction::CreateApp
                        | AdminAction::UpdateApp
                        | AdminAction::ReadApp
                        | AdminAction::ProvisionGrant
                ) {
                    return None;
                }
                Some(ParentScope::Project {
                    tenant: tenant.clone(),
                    project: project.to_owned(),
                })
            }
        },
        AdminParent::Connection(parent) => {
            let AdminNamespace::Tenant(tenant) = &context.namespace else {
                return None;
            };
            let project = parent
                .project_id
                .as_option()
                .map(|id| id.value.as_str())
                .filter(|id| !id.is_empty())?;
            if !matches!(action, AdminAction::ReadConnection | AdminAction::DisconnectConnection) {
                return None;
            }
            Some(ParentScope::Project {
                tenant: tenant.clone(),
                project: project.to_owned(),
            })
        }
    }
}

/// Why a subject-derived caller was not admitted.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AdmissionError {
    /// The subject is not this endpoint's subject.
    #[error("subject is outside the connector control endpoint")]
    OutsideEndpoint,
    /// The principal tokens are not a subject principal.
    #[error("subject principal is invalid: {0}")]
    Principal(#[from] SubjectPrincipalError),
    /// The tenant token is not a valid NATS token.
    #[error("tenant token is invalid: {0}")]
    Tenant(#[from] SubjectTokenViolationError),
    /// The tenant is missing, inactive, or not the subject's tenant.
    #[error("tenant is not live for this subject")]
    TenantNotLive,
    /// The principal is missing, inactive, or not the subject's principal.
    #[error("principal is not live for this subject")]
    PrincipalNotLive,
    /// Connector control is an operator surface; a service is not a human.
    #[error("principal is not a human operator")]
    NotHumanOperator,
    /// The authority facts name another tenant.
    #[error("tenant facts do not match the subject")]
    WrongTenant,
    /// The authority facts name another principal.
    #[error("principal facts do not match the subject")]
    WrongPrincipal,
}

struct ParsedSubject {
    caller: SubjectCaller,
}

/// Production-side `RequestAuthenticator` and `AdminAuthorizer`.
pub struct OperatorAdmission<A> {
    prefix: DottedNatsToken,
    tenant: TenantBinding,
    authority: A,
}

impl<A> OperatorAdmission<A> {
    /// Builds an adapter for `prefix` and the tenant binding.
    pub fn new(
        prefix: impl AsRef<str>,
        tenant: TenantBinding,
        authority: A,
    ) -> Result<Self, OperatorAdmissionConfigError> {
        let prefix = DottedNatsToken::new(prefix).map_err(OperatorAdmissionConfigError::Prefix)?;
        if let TenantBinding::Fixed(value) = &tenant {
            NatsToken::new(value).map_err(OperatorAdmissionConfigError::Tenant)?;
        }
        Ok(Self {
            prefix,
            tenant,
            authority,
        })
    }

    /// Returns the authority source.
    pub const fn authority(&self) -> &A {
        &self.authority
    }

    fn parse_subject(&self, subject: &str) -> Result<ParsedSubject, AdmissionError> {
        let tokens: Vec<&str> = subject.split('.').collect();
        let mut index = 0;

        let tenant = match &self.tenant {
            TenantBinding::Subject => {
                let raw = tokens.get(index).ok_or(AdmissionError::OutsideEndpoint)?;
                let token = NatsToken::new(raw)?;
                index += 1;
                Some(token.as_str().to_owned())
            }
            TenantBinding::Platform | TenantBinding::Fixed(_) => None,
        };

        for expected in self.prefix.as_str().split('.') {
            if tokens.get(index) != Some(&expected) {
                return Err(AdmissionError::OutsideEndpoint);
            }
            index += 1;
        }

        let (Some(kind), Some(id), Some(service), Some(method), None) = (
            tokens.get(index),
            tokens.get(index + 1),
            tokens.get(index + 2),
            tokens.get(index + 3),
            tokens.get(index + 4),
        ) else {
            return Err(AdmissionError::OutsideEndpoint);
        };

        let service = ControlService::parse(service).ok_or(AdmissionError::OutsideEndpoint)?;
        if !service.allows_method(method) {
            return Err(AdmissionError::OutsideEndpoint);
        }
        let principal = SubjectPrincipal::from_tokens(kind, id)?;

        Ok(ParsedSubject {
            caller: SubjectCaller { tenant, principal },
        })
    }
}

impl<A> RequestAuthenticator for OperatorAdmission<A>
where
    A: AdmissionAuthority,
{
    fn authenticate(&self, metadata: RequestMetadata<'_>) -> Result<AdminContext, ServiceFault> {
        let parsed = self
            .parse_subject(metadata.subject)
            .map_err(|error| admission_fault(&error))?;
        let facts = match self.authority.admission_facts(&parsed.caller) {
            Ok(facts) => facts,
            Err(AuthorityError::Denied) => return Err(unauthenticated()),
            Err(AuthorityError::Unavailable) => return Err(authority_unavailable()),
        };
        AuthorityEvaluator::admit(&parsed.caller, &self.tenant, &facts).map_err(|error| admission_fault(&error))
    }
}

impl<A> AdminAuthorizer for OperatorAdmission<A>
where
    A: ActionAuthority,
{
    fn authorize(&self, context: &AdminContext, action: AdminAction, parent: &AdminParent) -> Result<(), AdminError> {
        let facts = match self.authority.action_facts(context, action, parent) {
            Ok(facts) => facts,
            Err(AuthorityError::Denied) => return Err(AdminError::PermissionDenied),
            Err(AuthorityError::Unavailable) => {
                return Err(AdminError::Unavailable(
                    "connector authority facts are unavailable".to_owned(),
                ));
            }
        };
        AuthorityEvaluator::authorize(context, action, parent, &facts)
    }
}

impl<A: ActionAuthority> ConnectionAuthorizer for OperatorAdmission<A> {
    fn authorize_project(
        &self,
        context: &AdminContext,
        action: ConnectionAction,
        parent: &types::ProjectResourceParent,
    ) -> Result<(), ConnectionControlError> {
        let action = match action {
            ConnectionAction::ReadStatus => AdminAction::ReadConnection,
            ConnectionAction::Disconnect => AdminAction::DisconnectConnection,
        };
        self.authorize(context, action, &AdminParent::Connection(parent.clone()))
            .map_err(connection_control_error)?;
        Ok(())
    }

    fn authorize_owner(
        &self,
        context: &AdminContext,
        action: ConnectionAction,
        authority: &ConnectionAuthority,
    ) -> Result<(), ConnectionControlError> {
        authority.require_owner(context)?;
        self.authorize_project(context, action, &authority.resource_parent)
    }
}

/// Explicit personal consent policy for `ConsentControl` with the trusted
/// browser resolver. The resolver verifies the browser, method, release and
/// ProviderApp. This policy separately checks live project access and owner.
pub struct PersonalConsentAuthorizer<A>(OperatorAdmission<A>);

impl<A: ActionAuthority> OperatorAdmission<A> {
    pub fn personal_consent(self) -> PersonalConsentAuthorizer<A> {
        PersonalConsentAuthorizer(self)
    }
}

impl<A: ActionAuthority> crate::authorization_attempts::ConsentAuthorizer for PersonalConsentAuthorizer<A> {
    fn authorize(
        &self,
        context: &ConsentContext,
        action: ConsentAction,
        parent: &types::ProjectResourceParent,
        owner: Option<&types::ConnectionOwner>,
    ) -> Result<(), ConsentError> {
        if !matches!(action, ConsentAction::StartConnect | ConsentAction::Reconnect)
            || context.tenant.is_empty()
            || context.principal.is_empty()
            || !match &self.0.tenant {
                TenantBinding::Platform => false,
                TenantBinding::Subject => true,
                TenantBinding::Fixed(tenant) => tenant == &context.tenant,
            }
        {
            return Err(ConsentError::PermissionDenied);
        }
        // Reconnect first checks the parent before loading the stored owner.
        match owner.and_then(|value| value.owner.as_ref()) {
            Some(types::connection_owner::Owner::Person(person))
                if person
                    .principal_id
                    .as_option()
                    .is_some_and(|id| id.value == context.principal) => {}
            None if owner.is_none() && action == ConsentAction::Reconnect => {}
            _ => return Err(ConsentError::PermissionDenied),
        }
        let context = AdminContext {
            namespace: AdminNamespace::Tenant(context.tenant.clone()),
            principal: context.principal.clone(),
        };
        let app = AdminParent::App(types::ProviderAppParent {
            scope: Some(types::provider_app_parent::Scope::Project(Box::new(parent.clone()))),
        });
        self.0
            .authorize(&context, AdminAction::ProvisionGrant, &app)
            .map_err(|error| match error {
                AdminError::Unavailable(message) => ConsentError::AuthorizationUnavailable(message),
                _ => ConsentError::PermissionDenied,
            })
    }
}

/// Pure evaluator over live authority facts.
pub struct AuthorityEvaluator;

impl AuthorityEvaluator {
    /// Verifies the subject-derived caller against live admission facts.
    pub fn admit(
        caller: &SubjectCaller,
        binding: &TenantBinding,
        facts: &AdmissionFacts,
    ) -> Result<AdminContext, AdmissionError> {
        let principal = facts.principal.as_ref().ok_or(AdmissionError::PrincipalNotLive)?;
        if !principal.active {
            return Err(AdmissionError::PrincipalNotLive);
        }
        if principal.kind != caller.kind() || principal.id != caller.principal_id().as_str() {
            return Err(AdmissionError::WrongPrincipal);
        }
        if principal.kind != PrincipalKind::Person {
            return Err(AdmissionError::NotHumanOperator);
        }

        let namespace = match binding {
            TenantBinding::Platform => {
                if caller.tenant.is_some() || principal.tenant.is_some() || facts.tenant.is_some() {
                    return Err(AdmissionError::WrongTenant);
                }
                AdminNamespace::Platform
            }
            TenantBinding::Subject => {
                let tenant = caller.tenant.as_deref().ok_or(AdmissionError::WrongTenant)?;
                let tenant_fact = facts.tenant.as_ref().ok_or(AdmissionError::TenantNotLive)?;
                if !tenant_fact.active || tenant_fact.id != tenant {
                    return Err(AdmissionError::TenantNotLive);
                }
                if principal.tenant.as_deref() != Some(tenant) {
                    return Err(AdmissionError::WrongTenant);
                }
                AdminNamespace::Tenant(tenant.to_owned())
            }
            TenantBinding::Fixed(expected) => {
                if caller.tenant.is_some() {
                    return Err(AdmissionError::WrongTenant);
                }
                let tenant_fact = facts.tenant.as_ref().ok_or(AdmissionError::TenantNotLive)?;
                if !tenant_fact.active || &tenant_fact.id != expected {
                    return Err(AdmissionError::TenantNotLive);
                }
                if principal.tenant.as_deref() != Some(expected.as_str()) {
                    return Err(AdmissionError::WrongTenant);
                }
                AdminNamespace::Tenant(expected.clone())
            }
        };

        Ok(AdminContext {
            namespace,
            principal: principal.id.clone(),
        })
    }

    /// Authorizes one action against the exact live tenant/project scope.
    pub fn authorize(
        context: &AdminContext,
        action: AdminAction,
        parent: &AdminParent,
        facts: &AuthorityFacts,
    ) -> Result<(), AdminError> {
        let principal = facts.admission.principal.as_ref().ok_or(AdminError::PermissionDenied)?;
        if !principal.active || principal.kind != PrincipalKind::Person || principal.id != context.principal {
            return Err(AdminError::PermissionDenied);
        }

        match &context.namespace {
            AdminNamespace::Platform => {
                if principal.tenant.is_some() || facts.admission.tenant.is_some() {
                    return Err(AdminError::PermissionDenied);
                }
            }
            AdminNamespace::Tenant(tenant) => {
                let tenant_fact = facts.admission.tenant.as_ref().ok_or(AdminError::PermissionDenied)?;
                if !tenant_fact.active
                    || &tenant_fact.id != tenant
                    || principal.tenant.as_deref() != Some(tenant.as_str())
                {
                    return Err(AdminError::PermissionDenied);
                }
            }
        }

        match parent {
            AdminParent::Catalog(parent) => {
                let connector = parent
                    .connector_id
                    .as_option()
                    .map(|id| id.value.as_str())
                    .unwrap_or_default();
                if connector.is_empty() || !matches!(context.namespace, AdminNamespace::Platform) {
                    return Err(AdminError::PermissionDenied);
                }
                match action {
                    AdminAction::PublishRelease => require(facts, &AuthorityGrant::CatalogMaintainer),
                    AdminAction::ReadRelease => {
                        if facts.grants.contains(&AuthorityGrant::CatalogMaintainer)
                            || facts.grants.contains(&AuthorityGrant::PlatformOperator)
                        {
                            Ok(())
                        } else {
                            Err(AdminError::PermissionDenied)
                        }
                    }
                    AdminAction::DeprecateRelease => require(facts, &AuthorityGrant::CatalogMaintainer),
                    AdminAction::BlockRelease => require(facts, &AuthorityGrant::PlatformOperator),
                    _ => Err(AdminError::PermissionDenied),
                }
            }
            AdminParent::App(parent) => match parent.scope.as_ref() {
                Some(types::provider_app_parent::Scope::Platform(_)) => {
                    if !matches!(context.namespace, AdminNamespace::Platform) {
                        return Err(AdminError::PermissionDenied);
                    }
                    match action {
                        AdminAction::CreateApp | AdminAction::UpdateApp | AdminAction::ReadApp => {
                            require(facts, &AuthorityGrant::PlatformOperator)
                        }
                        _ => Err(AdminError::PermissionDenied),
                    }
                }
                Some(types::provider_app_parent::Scope::Project(project)) => {
                    let (tenant, project) = live_project(context, project, facts)?;
                    match action {
                        AdminAction::CreateApp | AdminAction::UpdateApp | AdminAction::ReadApp => {
                            require(facts, &AuthorityGrant::ProjectAdmin { tenant, project })
                        }
                        AdminAction::ProvisionGrant => {
                            require(facts, &AuthorityGrant::ProjectAccess { tenant, project })
                        }
                        _ => Err(AdminError::PermissionDenied),
                    }
                }
                None => Err(AdminError::PermissionDenied),
            },
            AdminParent::Connection(parent) => match action {
                AdminAction::ReadConnection | AdminAction::DisconnectConnection => {
                    let (tenant, project) = live_project(context, parent, facts)?;
                    require(facts, &AuthorityGrant::ProjectAccess { tenant, project })
                }
                _ => Err(AdminError::PermissionDenied),
            },
        }
    }
}

fn live_project(
    context: &AdminContext,
    parent: &types::ProjectResourceParent,
    facts: &AuthorityFacts,
) -> Result<(String, String), AdminError> {
    let AdminNamespace::Tenant(tenant) = &context.namespace else {
        return Err(AdminError::PermissionDenied);
    };
    let id = parent
        .project_id
        .as_option()
        .map(|id| id.value.as_str())
        .filter(|id| !id.is_empty())
        .ok_or(AdminError::PermissionDenied)?;
    let project = facts.project.as_ref().ok_or(AdminError::PermissionDenied)?;
    if !project.active || project.id != id || &project.tenant != tenant {
        return Err(AdminError::PermissionDenied);
    }
    Ok((tenant.clone(), id.to_owned()))
}

fn require(facts: &AuthorityFacts, grant: &AuthorityGrant) -> Result<(), AdminError> {
    if facts.grants.contains(grant) {
        Ok(())
    } else {
        Err(AdminError::PermissionDenied)
    }
}

fn connection_control_error(error: AdminError) -> ConnectionControlError {
    match error {
        AdminError::InvalidArgument(message) => ConnectionControlError::InvalidArgument(message),
        AdminError::PageCursor(_) => ConnectionControlError::InvalidArgument("invalid page cursor".to_owned()),
        AdminError::ResourceNotAvailable => ConnectionControlError::ResourceNotAvailable,
        AdminError::PermissionDenied => ConnectionControlError::PermissionDenied,
        AdminError::RevisionConflict => ConnectionControlError::RevisionConflict,
        AdminError::IdempotencyConflict => ConnectionControlError::IdempotencyConflict,
        AdminError::RequestExpired => ConnectionControlError::RequestExpired,
        AdminError::OutcomeUnknown => ConnectionControlError::OutcomeUnknown,
        AdminError::Unavailable(message) => ConnectionControlError::Unavailable(message),
        AdminError::Internal(message) => ConnectionControlError::Internal(message),
    }
}

fn admission_fault(_error: &AdmissionError) -> ServiceFault {
    unauthenticated()
}

fn unauthenticated() -> ServiceFault {
    ServiceFault::new(Status {
        code: Code::UNAUTHENTICATED.to_i32(),
        message: "unauthenticated".to_owned(),
        details: Vec::new(),
    })
    .unwrap_or_else(|_| ServiceFault::invalid_argument("unauthenticated"))
}

fn authority_unavailable() -> ServiceFault {
    ServiceFault::new(Status {
        code: Code::UNAVAILABLE.to_i32(),
        message: "authority unavailable".to_owned(),
        details: Vec::new(),
    })
    .unwrap_or_else(|_| ServiceFault::internal("authority unavailable"))
}

pub mod static_onboarding;

mod constants;
#[cfg(test)]
mod live_authority_tests;
#[cfg(test)]
mod tests;
