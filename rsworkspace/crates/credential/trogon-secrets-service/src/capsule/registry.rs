use std::collections::BTreeMap;
use std::future::Future;

use trogon_credential_domain::RuntimeServiceId;

use crate::{RequesterXkey, TenantAccount};

/// The exact connections service registered for one tenant.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RegisteredCapsuleService {
    service: RuntimeServiceId,
    callback_sender_xkey: Option<RequesterXkey>,
}

impl RegisteredCapsuleService {
    pub fn new(service: RuntimeServiceId) -> Self {
        Self {
            service,
            callback_sender_xkey: None,
        }
    }

    pub fn with_callback_sender_xkey(mut self, xkey: RequesterXkey) -> Self {
        self.callback_sender_xkey = Some(xkey);
        self
    }

    pub fn service(&self) -> &RuntimeServiceId {
        &self.service
    }

    pub fn callback_sender_xkey(&self) -> Option<&RequesterXkey> {
        self.callback_sender_xkey.as_ref()
    }
}

/// The exact broker registered for one tenant and the recipient reply xkey
/// it presents when it consumes a capsule.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RegisteredCapsuleBroker {
    service: RuntimeServiceId,
    recipient_xkey: RequesterXkey,
}

impl RegisteredCapsuleBroker {
    pub fn new(service: RuntimeServiceId, recipient_xkey: RequesterXkey) -> Self {
        Self {
            service,
            recipient_xkey,
        }
    }

    pub fn service(&self) -> &RuntimeServiceId {
        &self.service
    }

    pub fn recipient_xkey(&self) -> &RequesterXkey {
        &self.recipient_xkey
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum CapsuleRegistryError {
    #[error("no capsule service registration exists for the caller")]
    NotFound,
    #[error("capsule service registry is unavailable")]
    Unavailable,
}

/// The authoritative registry of the platform services allowed to use
/// transaction capsules.
///
/// NATS authenticates the `service.{id}` principal in the subject, but this
/// checkout has no registry that says which principal is the connections
/// service, which is the broker, or which recipient reply xkey the broker
/// registered. That is the missing production authority. Implementations must
/// answer exactly and fail closed: an unknown tenant or service is
/// [`CapsuleRegistryError::NotFound`], and a registry that cannot answer is
/// [`CapsuleRegistryError::Unavailable`].
pub trait CapsuleServiceRegistry: Send + Sync + 'static {
    fn connections_service(
        &self,
        tenant: &TenantAccount,
    ) -> impl Future<Output = Result<RegisteredCapsuleService, CapsuleRegistryError>> + Send;

    fn broker(
        &self,
        tenant: &TenantAccount,
    ) -> impl Future<Output = Result<RegisteredCapsuleBroker, CapsuleRegistryError>> + Send;
}

/// One tenant's exact capsule service registration.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CapsuleServiceRegistration {
    tenant: TenantAccount,
    connections_service: RegisteredCapsuleService,
    broker_service: RuntimeServiceId,
    broker_recipient_xkey: RequesterXkey,
}

impl CapsuleServiceRegistration {
    pub fn new(
        tenant: TenantAccount,
        connections_service: RuntimeServiceId,
        broker_service: RuntimeServiceId,
        broker_recipient_xkey: RequesterXkey,
    ) -> Self {
        Self {
            tenant,
            connections_service: RegisteredCapsuleService::new(connections_service),
            broker_service,
            broker_recipient_xkey,
        }
    }

    pub fn tenant(&self) -> &TenantAccount {
        &self.tenant
    }

    pub fn connections_service(&self) -> &RuntimeServiceId {
        self.connections_service.service()
    }

    pub fn with_callback_sender_xkey(mut self, xkey: RequesterXkey) -> Self {
        self.connections_service = self.connections_service.with_callback_sender_xkey(xkey);
        self
    }

    pub fn broker_service(&self) -> &RuntimeServiceId {
        &self.broker_service
    }

    pub fn broker_recipient_xkey(&self) -> &RequesterXkey {
        &self.broker_recipient_xkey
    }
}

/// An explicit deployment-time snapshot of capsule service registrations.
///
/// This is not a live registry and has no permissive default: every tenant
/// must be named with its exact connections service, broker service, and
/// broker recipient xkey. Replace it with the authoritative
/// [`CapsuleServiceRegistry`] when that API exists.
#[derive(Clone, Debug, Default)]
pub struct StaticCapsuleRegistry {
    registrations: BTreeMap<TenantAccount, CapsuleServiceRegistration>,
}

impl StaticCapsuleRegistry {
    pub fn new(
        registrations: impl IntoIterator<Item = CapsuleServiceRegistration>,
    ) -> Result<Self, StaticCapsuleRegistryError> {
        let mut by_tenant = BTreeMap::new();
        for registration in registrations {
            let tenant = registration.tenant().clone();
            if by_tenant.insert(tenant.clone(), registration).is_some() {
                return Err(StaticCapsuleRegistryError::DuplicateTenant(tenant));
            }
        }
        Ok(Self {
            registrations: by_tenant,
        })
    }

    #[cfg(feature = "connector-authority")]
    pub(crate) fn for_tenant(&self, tenant: &TenantAccount) -> Result<Self, CapsuleRegistryError> {
        let registration = self.registrations.get(tenant).ok_or(CapsuleRegistryError::NotFound)?;
        Ok(Self {
            registrations: BTreeMap::from([(tenant.clone(), registration.clone())]),
        })
    }
}

impl CapsuleServiceRegistry for StaticCapsuleRegistry {
    async fn connections_service(
        &self,
        tenant: &TenantAccount,
    ) -> Result<RegisteredCapsuleService, CapsuleRegistryError> {
        let registration = self.registrations.get(tenant).ok_or(CapsuleRegistryError::NotFound)?;
        Ok(registration.connections_service.clone())
    }

    async fn broker(&self, tenant: &TenantAccount) -> Result<RegisteredCapsuleBroker, CapsuleRegistryError> {
        let registration = self.registrations.get(tenant).ok_or(CapsuleRegistryError::NotFound)?;
        Ok(RegisteredCapsuleBroker::new(
            registration.broker_service().clone(),
            registration.broker_recipient_xkey().clone(),
        ))
    }
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum StaticCapsuleRegistryError {
    #[error("capsule service registration is duplicated for tenant {0}")]
    DuplicateTenant(TenantAccount),
}

/// Fail-closed stand-in for the missing production registry.
#[derive(Clone, Copy, Debug, Default)]
pub struct UnavailableCapsuleRegistry;

impl CapsuleServiceRegistry for UnavailableCapsuleRegistry {
    async fn connections_service(
        &self,
        _tenant: &TenantAccount,
    ) -> Result<RegisteredCapsuleService, CapsuleRegistryError> {
        Err(CapsuleRegistryError::Unavailable)
    }

    async fn broker(&self, _tenant: &TenantAccount) -> Result<RegisteredCapsuleBroker, CapsuleRegistryError> {
        Err(CapsuleRegistryError::Unavailable)
    }
}
