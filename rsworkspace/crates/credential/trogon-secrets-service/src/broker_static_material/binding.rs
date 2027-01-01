//! Authoritative Connection and credential-state reads for static material.
//!
//! The binding source resolves the exact admitted Connection, finds the
//! current role binding in its authorization record, loads the credential
//! state for that binding's opaque `SecretRef`, and resolves the store's own
//! reference for the credential's current version. No value comes from the
//! acquisition request, and there is no role-to-secret index.

use std::error::Error;
use std::future::Future;

use trogon_credential_domain::CredentialRef;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ConnectionRef, CredentialResourceParent, Digest, credential_resource_parent,
};
use trogonai_connections_proto::connections::v1alpha1::{AuthorizationRecord, ConnectionLifecycle};
use trogonai_credential_broker_proto::v1alpha1::StaticCredentialKind;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::{SecretRef, SecretVersionRef};
use trogonai_secrets_credentials_proto::v1alpha1::{
    CredentialKind, CredentialLifecycle, CredentialPurpose, CredentialSubject, credential_subject,
};

use crate::broker::admission::{AdmissionError, ConnectionHistory, UnavailableFacts};
use crate::broker_credential_history::CredentialHistoryRead;
use crate::broker_material::BindingError;

use super::{AdmittedStaticCredential, SelectedStaticCredential, StaticCredentialBindingSource, valid_secret_ref};

/// The current Connection facts static selection needs.
#[derive(Clone, Debug, PartialEq)]
pub struct StaticConnection {
    pub connection_ref: ConnectionRef,
    pub configuration_digest: Digest,
    pub lifecycle: ConnectionLifecycle,
    pub authorization: AuthorizationRecord,
}

/// Why the authoritative Connection could not be read.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StaticConnectionError {
    Denied,
    Unavailable,
    Stale,
}

/// Reads the current Connection for one admitted static use.
pub trait StaticConnectionSource: Send + Sync {
    fn load(
        &self,
        reference: &ConnectionRef,
    ) -> impl Future<Output = Result<StaticConnection, StaticConnectionError>> + Send;
}

/// Adapts the broker admission Connection reader to static selection.
#[derive(Clone, Copy, Debug)]
pub struct ConnectionHistoryStaticConnections<H> {
    inner: H,
}

impl<H> ConnectionHistoryStaticConnections<H> {
    /// Reads Connection facts through `inner`.
    pub fn new(inner: H) -> Self {
        Self { inner }
    }
}

impl<H> StaticConnectionSource for ConnectionHistoryStaticConnections<H>
where
    H: ConnectionHistory,
{
    async fn load(&self, reference: &ConnectionRef) -> Result<StaticConnection, StaticConnectionError> {
        let connection = self.inner.connection(reference).await.map_err(map_admission)?;
        Ok(StaticConnection {
            connection_ref: connection.connection_ref,
            configuration_digest: connection.configuration_digest,
            lifecycle: connection.lifecycle,
            authorization: connection.authorization,
        })
    }
}

fn map_admission(error: AdmissionError) -> StaticConnectionError {
    match error {
        AdmissionError::Unavailable => StaticConnectionError::Unavailable,
        AdmissionError::Denied(_) => StaticConnectionError::Denied,
        AdmissionError::Stale => StaticConnectionError::Stale,
    }
}

/// The current credential-state facts static selection needs.
#[derive(Clone, Debug, PartialEq)]
pub struct StaticCredentialState {
    pub secret_ref: SecretRef,
    pub kind: CredentialKind,
    pub purpose: CredentialPurpose,
    pub lifecycle: CredentialLifecycle,
    pub current_version: SecretVersionRef,
    pub subject: CredentialSubject,
    pub resource_parent: CredentialResourceParent,
}

/// Reads the authoritative `secrets/credentials` fold for one admitted use.
///
/// The admitted value is supplied so an implementation can select the
/// custody namespace that owns the Connection before reading the fold.
pub trait StaticCredentialStateSource: Send + Sync {
    /// Error raised when the credential state cannot be read.
    type Error: Error + Send + Sync + 'static;

    /// Returns the current credential for `secret_ref`, or `None` when the
    /// stream has no genesis event.
    fn load(
        &self,
        admitted: &AdmittedStaticCredential,
        secret_ref: &SecretRef,
    ) -> impl Future<Output = Result<Option<StaticCredentialState>, Self::Error>> + Send;
}

/// Adapts one native credential history to the static state port.
#[derive(Clone, Copy, Debug)]
pub struct CredentialHistoryStaticState<C> {
    inner: C,
}

impl<C> CredentialHistoryStaticState<C> {
    /// Reads static credential state from `inner`.
    pub fn new(inner: C) -> Self {
        Self { inner }
    }
}

impl<C> StaticCredentialStateSource for CredentialHistoryStaticState<C>
where
    C: CredentialHistoryRead,
{
    type Error = C::Error;

    async fn load(
        &self,
        _admitted: &AdmittedStaticCredential,
        secret_ref: &SecretRef,
    ) -> Result<Option<StaticCredentialState>, Self::Error> {
        let snapshot = self.inner.load(secret_ref).await?;
        Ok(snapshot.present().map(static_credential_state))
    }
}

fn static_credential_state(
    credential: &trogonai_secrets_credentials_proto::state::v1alpha1::Credential,
) -> StaticCredentialState {
    StaticCredentialState {
        secret_ref: credential.secret_ref.as_option().cloned().unwrap_or_default(),
        kind: credential.kind.as_known().unwrap_or_default(),
        purpose: credential.purpose.as_known().unwrap_or_default(),
        lifecycle: credential.lifecycle.as_known().unwrap_or_default(),
        current_version: credential.current_version.as_option().cloned().unwrap_or_default(),
        subject: credential.subject.as_option().cloned().unwrap_or_default(),
        resource_parent: credential.resource_parent.as_option().cloned().unwrap_or_default(),
    }
}

/// Resolves the store's own reference for an authoritative secret version.
///
/// The implementation must translate the custody identity to the store
/// reference without accepting a caller-supplied path or version.
///
/// This tree has no reviewed mapping from the custody `SecretRef` to the
/// legacy store's `CredentialIdentity`. Production wiring must supply one;
/// [`UnavailableFacts`] keeps static acquisition fail-closed until it exists.
pub trait StaticStoreRefSource: Send + Sync {
    /// Error raised when the store reference cannot be resolved.
    type Error: Error + Send + Sync + 'static;

    /// Returns the store reference for exactly `version`.
    fn resolve(
        &self,
        admitted: &AdmittedStaticCredential,
        version: &SecretVersionRef,
    ) -> impl Future<Output = Result<CredentialRef, Self::Error>> + Send;
}

impl StaticStoreRefSource for UnavailableFacts {
    type Error = AdmissionError;

    async fn resolve(
        &self,
        _admitted: &AdmittedStaticCredential,
        _version: &SecretVersionRef,
    ) -> Result<CredentialRef, Self::Error> {
        Err(AdmissionError::Unavailable)
    }
}

/// Resolves the current Connection binding and credential material version.
#[derive(Clone, Copy, Debug)]
pub struct AuthoritativeStaticBindings<H, C, M> {
    connections: H,
    credentials: C,
    store_refs: M,
}

impl<H, C, M> AuthoritativeStaticBindings<H, C, M> {
    /// Uses the authoritative Connection, credential-state and store-reference
    /// sources.
    pub fn new(connections: H, credentials: C, store_refs: M) -> Self {
        Self {
            connections,
            credentials,
            store_refs,
        }
    }
}

impl<H, C, M> StaticCredentialBindingSource for AuthoritativeStaticBindings<H, C, M>
where
    H: StaticConnectionSource,
    C: StaticCredentialStateSource,
    M: StaticStoreRefSource,
{
    async fn select(&self, admitted: &AdmittedStaticCredential) -> Result<SelectedStaticCredential, BindingError> {
        if admitted.connection_ref.connection_id.as_option().is_none()
            || admitted.connection_ref.resource_parent.as_option().is_none()
        {
            return Err(BindingError::Denied);
        }
        let connection = self
            .connections
            .load(&admitted.connection_ref)
            .await
            .map_err(map_connection)?;
        if connection.connection_ref != admitted.connection_ref
            || connection.lifecycle != ConnectionLifecycle::Active
            || admitted.connection_ref.configuration_digest.as_option() != Some(&connection.configuration_digest)
        {
            return Err(BindingError::Denied);
        }
        if connection.authorization.authorization_generation != admitted.authorization_generation {
            return Err(BindingError::Stale);
        }

        let mut bindings = connection
            .authorization
            .bindings
            .iter()
            .filter(|binding| binding.role.as_option() == Some(&admitted.role));
        let binding = bindings.next().ok_or(BindingError::Denied)?;
        if bindings.next().is_some() {
            return Err(BindingError::Denied);
        }
        if binding.binding_generation != admitted.binding_generation {
            return Err(BindingError::Stale);
        }
        let secret_ref = binding.secret_ref.as_option().cloned().ok_or(BindingError::Denied)?;
        if !valid_secret_ref(&secret_ref) {
            return Err(BindingError::Denied);
        }

        let credential = self
            .credentials
            .load(admitted, &secret_ref)
            .await
            .map_err(|_| BindingError::Unavailable)?
            .ok_or(BindingError::Denied)?;
        let expected_kind = match admitted.kind {
            StaticCredentialKind::ApiKey => CredentialKind::ConnectorApiKey,
            StaticCredentialKind::Basic => CredentialKind::ConnectorBasic,
            _ => return Err(BindingError::Denied),
        };
        if credential.secret_ref != secret_ref
            || credential.kind != expected_kind
            || credential.purpose != CredentialPurpose::Live
            || credential.current_version.secret.as_option() != Some(&secret_ref)
            || credential.current_version.version == 0
        {
            return Err(BindingError::Denied);
        }
        let parent = admitted
            .connection_ref
            .resource_parent
            .as_option()
            .ok_or(BindingError::Denied)?;
        let subject_matches = match credential.subject.subject.as_ref() {
            Some(credential_subject::Subject::ConnectionRef(subject)) => {
                subject.connection_id.as_option() == admitted.connection_ref.connection_id.as_option()
                    && subject.resource_parent.as_option() == Some(parent)
            }
            _ => false,
        };
        let parent_matches = matches!(
            credential.resource_parent.scope.as_ref(),
            Some(credential_resource_parent::Scope::Project(project)) if project.as_ref() == parent
        );
        if !subject_matches || !parent_matches {
            return Err(BindingError::Denied);
        }

        let store_ref = self
            .store_refs
            .resolve(admitted, &credential.current_version)
            .await
            .map_err(|_| BindingError::Unavailable)?;
        if store_ref.version().get() != credential.current_version.version {
            return Err(BindingError::Denied);
        }

        Ok(SelectedStaticCredential {
            connection_ref: connection.connection_ref,
            secret_ref,
            store_ref,
            binding: binding.clone(),
            kind: credential.kind,
            lifecycle: credential.lifecycle,
        })
    }
}

fn map_connection(error: StaticConnectionError) -> BindingError {
    match error {
        StaticConnectionError::Denied => BindingError::Denied,
        StaticConnectionError::Unavailable => BindingError::Unavailable,
        StaticConnectionError::Stale => BindingError::Stale,
    }
}

#[cfg(test)]
mod tests;
