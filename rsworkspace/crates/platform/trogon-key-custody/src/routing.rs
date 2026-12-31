//! Server-side key routing for new and existing envelopes.
//!
//! [`DefaultKeyRouter`] resolves the tenant's current default for a new
//! envelope. [`OpenBaoKeyManagement`] resolves an exact KeyRef through the
//! admission view, joins it to the service-private locator and registration
//! access, and dispatches one provider operation. Existing envelopes keep
//! the KeyRef stored with them; the default is never consulted on unwrap.

use std::time::Duration;

use trogon_decider_runtime::StreamRead;
use trogon_key_management::{
    AuthenticatedBinding, Dek, KeyOperationError, KeyPurpose, KeyRef, KeyUsage, KeyUseDenialReason, TenantId,
    UnwrapDek, WrapDek, WrappedDek,
};
use trogon_key_management_openbao::{AdapterError, ExecuteHttp, OpenBaoTransit};
use trogonai_key_custody_proto::key_custody::v1alpha1 as pb;

use crate::default_key::{DefaultKeyLoadError, DefaultKeyRepository};
use crate::openbao_binding_validation::{
    self, NamespacedHttp, OpenBaoAuthTransport, OpenBaoRegistrationSource, OpenBaoTokenScope, OpenBaoTokenSource,
    ServiceLocatorError,
};
use crate::projection::{AdmissionView, AuthoritativeRegistrationReader, KeyCustodyProjection, RoutedKey};

/// Resolves the current default KeyRef for a new envelope and proves it is
/// live-admissible for the exact tenant and purpose.
#[derive(Clone, Debug)]
pub struct DefaultKeyRouter<S, P, A> {
    defaults: DefaultKeyRepository<S>,
    admission: AdmissionView<P, A>,
}

impl<S, P, A> DefaultKeyRouter<S, P, A> {
    pub fn new(defaults: DefaultKeyRepository<S>, admission: AdmissionView<P, A>) -> Self {
        Self { defaults, admission }
    }

    pub fn defaults(&self) -> &DefaultKeyRepository<S> {
        &self.defaults
    }

    pub fn admission(&self) -> &AdmissionView<P, A> {
        &self.admission
    }
}

impl<S, P, A> DefaultKeyRouter<S, P, A>
where
    S: StreamRead<str>,
    P: KeyCustodyProjection,
    A: AuthoritativeRegistrationReader,
{
    /// Resolves the default for a new envelope. The caller must persist the
    /// returned KeyRef with the envelope it writes; later reads use that
    /// stored reference rather than the current default.
    pub async fn resolve_for_new_envelope(
        &self,
        tenant: &TenantId,
        purpose: &KeyPurpose,
    ) -> Result<RoutedKey, DefaultKeyRoutingError<<S as StreamRead<str>>::Error>> {
        let default = self
            .defaults
            .latest_default(tenant.as_str(), purpose.as_str())
            .await
            .map_err(DefaultKeyRoutingError::Load)?
            .ok_or(DefaultKeyRoutingError::NoDefaultKey)?;
        if default.tenant != tenant.as_str() || default.purpose != purpose.as_str() {
            return Err(DefaultKeyRoutingError::StreamIdentityMismatch);
        }
        let key_ref = KeyRef::new(default.key_ref).map_err(|_| DefaultKeyRoutingError::InvalidKeyRef)?;
        let routed = self
            .admission
            .routed_key(&key_ref)
            .await
            .map_err(DefaultKeyRoutingError::Admission)?;
        if &routed.tenant != tenant || &routed.purpose != purpose {
            return Err(DefaultKeyRoutingError::BindingMismatch);
        }
        routed
            .binding
            .authorize(tenant, purpose, KeyUsage::Wrap)
            .map_err(DefaultKeyRoutingError::Admission)?;
        Ok(routed)
    }

    /// Resolves an existing envelope's stored KeyRef without consulting the
    /// default. The exact tenant and purpose must match the committed binding.
    pub async fn resolve_existing(
        &self,
        key_ref: &KeyRef,
        tenant: &TenantId,
        purpose: &KeyPurpose,
        usage: KeyUsage,
    ) -> Result<RoutedKey, KeyOperationError> {
        let routed = self.admission.routed_key(key_ref).await?;
        routed.binding.authorize(tenant, purpose, usage)?;
        Ok(routed)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DefaultKeyRoutingError<ReadError: std::error::Error + 'static> {
    #[error("default-key stream load failed: {0}")]
    Load(#[source] DefaultKeyLoadError<ReadError>),
    #[error("no default key has been selected for this tenant and purpose")]
    NoDefaultKey,
    #[error("default-key stream identity does not match the requested tenant and purpose")]
    StreamIdentityMismatch,
    #[error("the default key reference is invalid")]
    InvalidKeyRef,
    #[error("the resolved default is bound to a different tenant or purpose")]
    BindingMismatch,
    #[error("key admission failed: {0}")]
    Admission(KeyOperationError),
}

/// OpenBao-backed `KeyManagement` routing for one service instance.
///
/// The router holds no provider locator or credential in durable state. Each
/// operation resolves the exact KeyRef, reads the service-private locator,
/// resolves the registration's short-lived token, and builds an adapter whose
/// own admission view repeats the live checks before and after provider I/O.
#[derive(Clone)]
pub struct OpenBaoKeyManagement<P, A, G, R, H, T> {
    admission: AdmissionView<P, A>,
    registrations: G,
    records: R,
    http: H,
    tokens: T,
    timeout: Duration,
}

impl<P, A, G, R, H, T> OpenBaoKeyManagement<P, A, G, R, H, T> {
    pub fn new(
        admission: AdmissionView<P, A>,
        registrations: G,
        records: R,
        http: H,
        tokens: T,
        timeout: Duration,
    ) -> Self {
        Self {
            admission,
            registrations,
            records,
            http,
            tokens,
            timeout,
        }
    }

    pub fn admission(&self) -> &AdmissionView<P, A> {
        &self.admission
    }
}

impl<P, A, G, R, H, T> OpenBaoKeyManagement<P, A, G, R, H, T>
where
    P: KeyCustodyProjection + Clone,
    A: AuthoritativeRegistrationReader + Clone,
    G: OpenBaoRegistrationSource,
    R: crate::openbao_binding_validation::ProtectedBindingRecords,
    H: OpenBaoAuthTransport,
    T: OpenBaoTokenSource,
{
    async fn adapter_for(
        &self,
        routed: &RoutedKey,
    ) -> Result<OpenBaoTransit<NamespacedHttp<H::Http>, AdmissionView<P, A>>, KeyOperationError> {
        let facts = self
            .registrations
            .registration(&routed.key_backend_id)
            .await
            .map_err(|_| KeyOperationError::InternalFailure)?
            .ok_or(KeyOperationError::InternalFailure)?;
        if facts.key_backend_id != routed.key_backend_id
            || facts.tenant.as_deref() != Some(routed.tenant.as_str())
            || facts.revision != routed.registration_revision
        {
            return Err(KeyOperationError::BindingMismatch);
        }
        if facts.lifecycle != pb::KeyBackendLifecycle::Active {
            return Err(KeyOperationError::KeyUseDenied(KeyUseDenialReason::BackendNotActive));
        }
        if facts.admission != pb::KeyBackendAdmission::Enabled {
            return Err(KeyOperationError::KeyUseDenied(KeyUseDenialReason::BackendPaused));
        }
        let access = match facts.access.provider.as_ref() {
            Some(pb::key_backend_access::Provider::OpenBaoTransit(access)) => access.as_ref(),
            _ => return Err(KeyOperationError::InternalFailure),
        };
        let endpoint = access.endpoint.as_option().ok_or(KeyOperationError::InternalFailure)?;
        let address = reqwest::Url::parse(&endpoint.base_url).map_err(|_| KeyOperationError::InternalFailure)?;
        let mount = access
            .transit_mount
            .as_option()
            .map(|mount| mount.value.clone())
            .filter(|mount| !mount.is_empty())
            .ok_or(KeyOperationError::InternalFailure)?;
        let namespace = access
            .namespace
            .as_option()
            .map(|namespace| {
                reqwest::header::HeaderValue::from_str(&namespace.value).map_err(|_| KeyOperationError::InternalFailure)
            })
            .transpose()?;
        if self.tokens.scope() == OpenBaoTokenScope::Validation {
            return Err(KeyOperationError::InternalFailure);
        }
        let locator = openbao_binding_validation::read_service_locator(&self.records, &routed.key_ref)
            .await
            .map_err(|error| match error {
                ServiceLocatorError::Store(_) | ServiceLocatorError::Malformed => KeyOperationError::InternalFailure,
            })?
            .ok_or(KeyOperationError::InternalFailure)?;
        if locator.key_ref != routed.key_ref.as_str()
            || locator.key_backend_id != routed.key_backend_id
            || locator.tenant != routed.tenant.as_str()
            || locator.purpose != routed.purpose.as_str()
        {
            return Err(KeyOperationError::BindingMismatch);
        }
        let key_path = match locator.locator.provider.as_ref() {
            Some(pb::provider_key_locator::Provider::OpenBaoTransit(locator)) => locator
                .key_path
                .as_option()
                .map(|path| path.value.clone())
                .filter(|path| !path.is_empty())
                .ok_or(KeyOperationError::InternalFailure)?,
            _ => return Err(KeyOperationError::InternalFailure),
        };
        let (token, identity) = self
            .tokens
            .token_and_identity(access)
            .await
            .map_err(|_| KeyOperationError::ProviderUnavailable)?;
        let http = self
            .http
            .transport(access, identity)
            .await
            .map_err(|_| KeyOperationError::ProviderUnavailable)?;
        let http = NamespacedHttp::new(http, namespace);
        let mut transit = OpenBaoTransit::with_http(http, address, token, self.timeout, self.admission.clone())
            .map_err(|_| KeyOperationError::InternalFailure)?;
        transit
            .bind_key(routed.key_ref.clone(), mount, key_path)
            .map_err(|_| KeyOperationError::InternalFailure)?;
        Ok(transit)
    }
}

impl<P, A, G, R, H, T> WrapDek for OpenBaoKeyManagement<P, A, G, R, H, T>
where
    P: KeyCustodyProjection + Clone,
    A: AuthoritativeRegistrationReader + Clone,
    G: OpenBaoRegistrationSource,
    R: crate::openbao_binding_validation::ProtectedBindingRecords,
    H: OpenBaoAuthTransport,
    T: OpenBaoTokenSource,
{
    type Error = AdapterError<<H::Http as ExecuteHttp>::Error>;

    async fn wrap_dek(
        &self,
        key: &KeyRef,
        dek: Dek,
        binding: &AuthenticatedBinding,
    ) -> Result<WrappedDek, Self::Error> {
        let routed = self.admission.routed_key(key).await.map_err(AdapterError::Failure)?;
        if binding.tenant() != &routed.tenant || binding.purpose() != &routed.purpose {
            return Err(AdapterError::Failure(KeyOperationError::BindingMismatch));
        }
        let transit = self.adapter_for(&routed).await.map_err(AdapterError::Failure)?;
        transit.wrap_dek(key, dek, binding).await
    }
}

impl<P, A, G, R, H, T> UnwrapDek for OpenBaoKeyManagement<P, A, G, R, H, T>
where
    P: KeyCustodyProjection + Clone,
    A: AuthoritativeRegistrationReader + Clone,
    G: OpenBaoRegistrationSource,
    R: crate::openbao_binding_validation::ProtectedBindingRecords,
    H: OpenBaoAuthTransport,
    T: OpenBaoTokenSource,
{
    type Error = AdapterError<<H::Http as ExecuteHttp>::Error>;

    async fn unwrap_dek(
        &self,
        key: &KeyRef,
        wrapped: &WrappedDek,
        binding: &AuthenticatedBinding,
    ) -> Result<Dek, Self::Error> {
        let routed = self.admission.routed_key(key).await.map_err(AdapterError::Failure)?;
        if binding.tenant() != &routed.tenant || binding.purpose() != &routed.purpose {
            return Err(AdapterError::Failure(KeyOperationError::BindingMismatch));
        }
        let transit = self.adapter_for(&routed).await.map_err(AdapterError::Failure)?;
        transit.unwrap_dek(key, wrapped, binding).await
    }
}
