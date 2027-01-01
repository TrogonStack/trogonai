//! Authoritative token-set history behind custody material selection.
//!
//! `secrets/credentials` is the single-flight authority for a refresh. The
//! Connection projection may lag it, so the binding source overlays the
//! generation, fence and unsettled operation from the folded history before
//! any sealed token material is read. A binding whose store version is not the
//! history's current version is stale.

use std::error::Error;
use std::future::Future;
use std::time::{SystemTime, UNIX_EPOCH};

use trogon_decider_runtime::{StreamAppend, StreamRead};
use trogonai_identity_proto::trogonai::secrets::v1alpha1::{SecretRef, SecretVersionRef};
use trogonai_secrets_credentials_proto::state::v1alpha1::Credential;
use trogonai_secrets_credentials_proto::v1alpha1::{CredentialKind, CredentialLifecycle, CredentialPurpose};

use crate::broker_credential_history::{CredentialHistoryStore, CredentialHistoryStoreError};

use super::{BindingError, CredentialBindingSource, SelectedCredential, is_live_token_set_at};

/// The unsettled refresh recorded by the authoritative history.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UnsettledRefreshFacts {
    pub operation_id: String,
    pub expected_bundle_generation: u64,
    pub fence: u64,
    pub outcome_unknown: bool,
    /// `None` on legacy dispatches written before sender expiry was recorded.
    pub sender_expires_at: Option<SystemTime>,
}

pub(super) fn system_time(timestamp: &buffa_types::google::protobuf::Timestamp) -> Option<SystemTime> {
    let seconds = u64::try_from(timestamp.seconds).ok()?;
    let nanos = u32::try_from(timestamp.nanos).ok()?;
    if nanos >= 1_000_000_000 {
        return None;
    }
    UNIX_EPOCH.checked_add(std::time::Duration::new(seconds, nanos))
}

/// The authoritative facts of one live token set.
#[derive(Clone, Debug, PartialEq)]
pub struct AuthoritativeCredential {
    pub secret_ref: SecretRef,
    pub kind: CredentialKind,
    pub purpose: CredentialPurpose,
    pub lifecycle: CredentialLifecycle,
    pub current_version: SecretVersionRef,
    pub bundle_generation: u64,
    pub last_fence: u64,
    pub unsettled_refresh: Option<UnsettledRefreshFacts>,
}

/// Reads the authoritative `secrets/credentials` fold for one SecretRef.
pub trait AuthoritativeCredentialHistory: Send + Sync {
    /// Error raised when the history cannot be read.
    type Error: Error + Send + Sync + 'static;

    /// Returns the folded credential, or `None` when the stream has no
    /// genesis event.
    fn load(
        &self,
        secret_ref: &SecretRef,
    ) -> impl Future<Output = Result<Option<AuthoritativeCredential>, Self::Error>> + Send;
}

impl<S> AuthoritativeCredentialHistory for CredentialHistoryStore<S>
where
    S: StreamRead<str> + StreamAppend<str> + Send + Sync + 'static,
{
    type Error = CredentialHistoryStoreError;

    async fn load(&self, secret_ref: &SecretRef) -> Result<Option<AuthoritativeCredential>, Self::Error> {
        let snapshot = CredentialHistoryStore::load(self, secret_ref).await?;
        Ok(snapshot.present().map(authoritative_credential))
    }
}

fn authoritative_credential(credential: &Credential) -> AuthoritativeCredential {
    AuthoritativeCredential {
        secret_ref: credential.secret_ref.as_option().cloned().unwrap_or_default(),
        kind: credential.kind.as_known().unwrap_or_default(),
        purpose: credential.purpose.as_known().unwrap_or_default(),
        lifecycle: credential.lifecycle.as_known().unwrap_or_default(),
        current_version: credential.current_version.as_option().cloned().unwrap_or_default(),
        bundle_generation: credential.bundle_generation.unwrap_or_default(),
        last_fence: credential.last_fence.unwrap_or_default(),
        unsettled_refresh: credential
            .unsettled_refresh
            .as_option()
            .map(|unsettled| UnsettledRefreshFacts {
                operation_id: unsettled
                    .operation_id
                    .as_option()
                    .map(|operation| operation.value.clone())
                    .unwrap_or_default(),
                expected_bundle_generation: unsettled.expected_bundle_generation,
                fence: unsettled.fence,
                outcome_unknown: unsettled.outcome_unknown,
                sender_expires_at: unsettled.sender_expires_at.as_option().and_then(system_time),
            }),
    }
}

/// Wraps a binding source with the authoritative token-set history.
///
/// The inner source supplies the Connection's binding and the store's opaque
/// reference. This adapter refuses to release a binding whose store version
/// is not the history's current version, and overlays the generation, fence
/// and unsettled operation the refresh single-flight decision must use.
pub struct HistoryCheckedBindings<B, H> {
    inner: B,
    history: H,
}

impl<B, H> HistoryCheckedBindings<B, H> {
    /// Checks `inner` against the authoritative token-set history.
    pub fn new(inner: B, history: H) -> Self {
        Self { inner, history }
    }
}

impl<B, H> CredentialBindingSource for HistoryCheckedBindings<B, H>
where
    B: CredentialBindingSource,
    H: AuthoritativeCredentialHistory,
{
    async fn select(
        &self,
        request: &crate::broker::ports::CustodyMaterialRequest,
    ) -> Result<SelectedCredential, BindingError> {
        let mut selected = self.inner.select(request).await?;
        let credential = self
            .history
            .load(&selected.secret_ref)
            .await
            .map_err(|_| BindingError::Unavailable)?
            .ok_or(BindingError::Denied)?;
        if credential.secret_ref != selected.secret_ref
            || credential.kind != CredentialKind::OauthTokenSet
            || credential.purpose != CredentialPurpose::Live
        {
            return Err(BindingError::Denied);
        }
        if credential.current_version.secret.as_option() != Some(&selected.secret_ref)
            || credential.current_version.version != selected.store_ref.version().get()
            || !is_live_token_set_at(
                &selected.store_ref,
                &selected.secret_ref,
                credential.current_version.version,
            )
        {
            return Err(BindingError::Stale);
        }
        if selected.seal_binding.bundle_generation != credential.bundle_generation {
            return Err(BindingError::Stale);
        }
        selected.lifecycle = credential.lifecycle;
        selected.bundle_generation = credential.bundle_generation;
        selected.last_fence = credential.last_fence;
        selected.unsettled_refresh = credential.unsettled_refresh.is_some();
        Ok(selected)
    }
}
