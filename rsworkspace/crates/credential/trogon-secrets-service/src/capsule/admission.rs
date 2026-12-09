use std::future::Future;

use trogon_credential_domain::RuntimeServiceId;

use crate::{ReleaseCaller, RequesterXkey, TenantAccount};

use super::registry::{CapsuleRegistryError, CapsuleServiceRegistry};

/// The caller of a capsule verb, read from the subject it arrived on.
///
/// The tenant is the subject's first token and the service is the
/// `service.{id}` principal after the domain and version. Nothing the caller
/// wrote in the payload or headers takes part. Which service may open, and
/// which may consume, is [`CapsuleAdmission`]'s decision, not this type's.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CapsuleCaller {
    tenant: TenantAccount,
    service: RuntimeServiceId,
}

impl CapsuleCaller {
    /// Builds a caller for trusted in-process composition, where no NATS
    /// subject exists. Transport admission must keep using
    /// [`Self::from_open_subject`] and [`Self::from_consume_subject`].
    pub fn from_registered_service(tenant: TenantAccount, service: RuntimeServiceId) -> Self {
        Self { tenant, service }
    }

    /// Reads
    /// `{tenant}.secrets.v1.service.{id}.SecretExchangeService.OpenTransactionCapsule`.
    pub fn from_open_subject(subject: &str) -> Result<Self, CapsuleCallerError> {
        Self::from_subject(subject, "OpenTransactionCapsule")
    }

    /// Reads
    /// `{tenant}.secrets.v1.service.{id}.SecretExchangeService.ConsumeTransactionCapsule`.
    pub fn from_consume_subject(subject: &str) -> Result<Self, CapsuleCallerError> {
        Self::from_subject(subject, "ConsumeTransactionCapsule")
    }

    fn from_subject(subject: &str, verb: &str) -> Result<Self, CapsuleCallerError> {
        let tokens: Vec<&str> = subject.split('.').collect();
        let [tenant, "secrets", "v1", kind, id, "SecretExchangeService", actual] = tokens[..] else {
            return Err(CapsuleCallerError::OutsideEndpoint);
        };
        if actual != verb {
            return Err(CapsuleCallerError::OutsideEndpoint);
        }
        let caller = ReleaseCaller::from_route_tokens(tenant, kind, id).map_err(CapsuleCallerError::Caller)?;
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

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum CapsuleCallerError {
    #[error("subject does not name a capsule endpoint")]
    OutsideEndpoint,
    #[error("subject does not name a service caller")]
    Caller(#[from] crate::ReleaseCallerError),
}

/// The exact tenant, custody project and authorization attempt a capsule is
/// bound to.
///
/// The tenant comes from the caller subject; the project and attempt come from
/// the request's `AuthorizationAttemptRef`. All three must match on consume.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CapsuleScope {
    tenant: TenantAccount,
    project: String,
    attempt: String,
}

impl CapsuleScope {
    pub fn new(
        tenant: TenantAccount,
        project: impl Into<String>,
        attempt: impl Into<String>,
    ) -> Result<Self, CapsuleScopeError> {
        let project = project.into();
        let attempt = attempt.into();
        if !component(&project) {
            return Err(CapsuleScopeError::Project);
        }
        if !component(&attempt) {
            return Err(CapsuleScopeError::Attempt);
        }
        Ok(Self {
            tenant,
            project,
            attempt,
        })
    }

    pub fn tenant(&self) -> &TenantAccount {
        &self.tenant
    }

    pub fn project(&self) -> &str {
        &self.project
    }

    pub fn attempt(&self) -> &str {
        &self.attempt
    }
}

fn component(value: &str) -> bool {
    !value.is_empty() && value.len() <= 256 && !value.chars().any(char::is_control)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum CapsuleScopeError {
    #[error("custody project is empty, too long, or has control characters")]
    Project,
    #[error("authorization attempt is empty, too long, or has control characters")]
    Attempt,
}

/// The registered recipient a consume is admitted for.
///
/// The xkey comes from the caller's registration, not from the request. The
/// custody core compares it with the presented `RequesterXkey` before it seals
/// anything, so a caller cannot substitute another recipient.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AdmittedCapsuleRecipient {
    xkey: RequesterXkey,
}

impl AdmittedCapsuleRecipient {
    pub fn new(xkey: RequesterXkey) -> Self {
        Self { xkey }
    }

    pub fn xkey(&self) -> &RequesterXkey {
        &self.xkey
    }

    pub fn into_xkey(self) -> RequesterXkey {
        self.xkey
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum CapsuleAdmissionError {
    #[error("capsule caller is not admitted")]
    Denied,
    #[error("capsule admission is unavailable")]
    Unavailable,
}

/// The live authority for capsule callers and their registered recipient keys.
///
/// The production implementation is [`RegisteredCapsuleAdmission`] over a
/// [`CapsuleServiceRegistry`]. The in-memory implementation in this module's
/// tests is a test double, not a permissive production default.
pub trait CapsuleAdmission: Send + Sync + 'static {
    fn admit_open(
        &self,
        caller: &CapsuleCaller,
        scope: &CapsuleScope,
    ) -> impl Future<Output = Result<(), CapsuleAdmissionError>> + Send;

    fn admit_consume(
        &self,
        caller: &CapsuleCaller,
        scope: &CapsuleScope,
        presented_xkey: &RequesterXkey,
    ) -> impl Future<Output = Result<AdmittedCapsuleRecipient, CapsuleAdmissionError>> + Send;
}

/// Production-facing [`CapsuleAdmission`] backed by the exact service
/// registrations in a [`CapsuleServiceRegistry`].
///
/// Open admits only the registered connections service. Consume admits only
/// the registered broker and only when the xkey it presents is the broker's
/// registered recipient reply xkey. A registry miss is `Denied`; a registry
/// that cannot answer is `Unavailable`.
#[derive(Clone, Debug)]
pub struct RegisteredCapsuleAdmission<R> {
    registry: R,
}

impl<R> RegisteredCapsuleAdmission<R> {
    pub fn new(registry: R) -> Self {
        Self { registry }
    }
}

impl<R> CapsuleAdmission for RegisteredCapsuleAdmission<R>
where
    R: CapsuleServiceRegistry,
{
    async fn admit_open(&self, caller: &CapsuleCaller, scope: &CapsuleScope) -> Result<(), CapsuleAdmissionError> {
        if caller.tenant() != scope.tenant() {
            return Err(CapsuleAdmissionError::Denied);
        }
        let registered = self
            .registry
            .connections_service(caller.tenant())
            .await
            .map_err(registry_error)?;
        if registered.service() != caller.service() {
            return Err(CapsuleAdmissionError::Denied);
        }
        Ok(())
    }

    async fn admit_consume(
        &self,
        caller: &CapsuleCaller,
        scope: &CapsuleScope,
        presented_xkey: &RequesterXkey,
    ) -> Result<AdmittedCapsuleRecipient, CapsuleAdmissionError> {
        if caller.tenant() != scope.tenant() {
            return Err(CapsuleAdmissionError::Denied);
        }
        let registered = self.registry.broker(caller.tenant()).await.map_err(registry_error)?;
        if registered.service() != caller.service() || registered.recipient_xkey() != presented_xkey {
            return Err(CapsuleAdmissionError::Denied);
        }
        Ok(AdmittedCapsuleRecipient::new(registered.recipient_xkey().clone()))
    }
}

fn registry_error(error: CapsuleRegistryError) -> CapsuleAdmissionError {
    match error {
        CapsuleRegistryError::NotFound => CapsuleAdmissionError::Denied,
        CapsuleRegistryError::Unavailable => CapsuleAdmissionError::Unavailable,
    }
}
