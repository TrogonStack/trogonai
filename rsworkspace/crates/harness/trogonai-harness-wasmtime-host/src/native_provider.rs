//! Native credential resolution behind the host-provider boundary.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use trogonai_harness_auth::session_store::SessionStore;
use trogonai_harness_auth::transport::OAuthTransport;
use trogonai_harness_auth::{CredentialResolver, LoadMode, SelectedCredential};
use trogonai_harness_contracts::provider::{
    EventStream, ProviderAdmission, ProviderError, ProviderRequest, StreamProvider,
};
use trogonai_harness_gateway::{GatewayEndpoint, GatewayProvider, HostOAuthTransport};
use trogonai_harness_host::{CancelToken, Clock, Environment, PrivateStore, SecretStore, Timer};
use trogonai_harness_host_native::NativeHttpTransport;
use trogonai_harness_types::{Credential, CredentialAccountId, ModelId, TeamId, UnixMillis};

use crate::host_provider_service::{HostProviderBackend, HostProviderLease, LeaseAuthorization};

#[derive(Debug)]
struct ResolvedAuthority {
    credential: Credential,
    account: Option<CredentialAccountId>,
    team: Option<TeamId>,
    generation: u64,
    refresh_after: Option<UnixMillis>,
}

impl ResolvedAuthority {
    fn from_selected(selected: SelectedCredential, generation: u64, now: UnixMillis) -> Result<Self, ProviderError> {
        if selected.needs_refresh_at(now) {
            return Err(ProviderError::Unauthorized(
                "credential refresh did not produce live authority".to_owned(),
            ));
        }
        let account = selected
            .account_id()
            .map(CredentialAccountId::parse)
            .transpose()
            .map_err(|_| ProviderError::Unauthorized("credential account identity is invalid".to_owned()))?;
        let team = selected
            .gateway_team()
            .map(TeamId::parse)
            .transpose()
            .map_err(|_| ProviderError::Unauthorized("credential team identity is invalid".to_owned()))?;
        Ok(Self {
            credential: selected.token,
            account,
            team,
            generation,
            refresh_after: selected.refresh_after,
        })
    }

    fn provider<T>(&self, transport: T) -> GatewayProvider<T> {
        let provider = GatewayProvider::new(transport, self.credential.clone());
        match &self.team {
            Some(team) => provider.billed_to(team.as_str()),
            None => provider,
        }
    }

    /// The turn stream, with the same ten-minute stall watch as the other
    /// agent routes. Catalog and model lookups stay on [`Self::provider`].
    fn streaming<T>(
        &self,
        transport: T,
        clock: Arc<dyn Clock>,
        timer: Arc<dyn Timer>,
        cancel: CancelToken,
    ) -> GatewayProvider<T> {
        self.provider(transport).for_agent_stream(
            trogonai_harness_gateway::retry::DEFAULT_ATTEMPT_LIMIT,
            clock,
            timer,
            cancel,
        )
    }
}

pub(crate) struct NativeCredentialProvider {
    sessions: SessionStore,
    secrets: Arc<dyn SecretStore>,
    oauth: Arc<dyn OAuthTransport>,
    environment: Arc<dyn Environment>,
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    http: NativeHttpTransport,
    cancel: CancelToken,
    generation: AtomicU64,
    lease: HostProviderLease,
}

impl std::fmt::Debug for NativeCredentialProvider {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("NativeCredentialProvider")
            .field("secrets", &self.secrets.backend_label())
            .finish_non_exhaustive()
    }
}

impl NativeCredentialProvider {
    pub(crate) fn new(
        home: PrivateStore,
        secrets: Arc<dyn SecretStore>,
        environment: Arc<dyn Environment>,
        clock: Arc<dyn Clock>,
        timer: Arc<dyn Timer>,
        cancel: CancelToken,
        lease: HostProviderLease,
    ) -> Self {
        let http = NativeHttpTransport::new();
        Self {
            sessions: SessionStore::new(home, Arc::clone(&clock), Arc::clone(&timer)),
            secrets,
            oauth: Arc::new(HostOAuthTransport::new(http.clone(), Arc::clone(&timer))),
            environment,
            clock,
            timer,
            http,
            cancel,
            generation: AtomicU64::new(0),
            lease,
        }
    }

    fn authorize_destination(&self, url: &str, refreshed: bool) -> Result<LeaseAuthorization, ProviderError> {
        let now = UnixMillis::from_system_time(self.clock.now())
            .ok_or_else(|| ProviderError::Unauthorized("the host clock cannot validate authority".to_owned()))?;
        self.lease
            .authorize_url(now, url, None, refreshed)
            .map_err(|error| ProviderError::Unauthorized(error.to_string()))
    }

    async fn selected(&self, cancel: &CancelToken) -> Result<SelectedCredential, ProviderError> {
        let resolution = CredentialResolver::new(
            &self.sessions,
            self.secrets.as_ref(),
            self.oauth.as_ref(),
            self.environment.as_ref(),
            self.clock.as_ref(),
        )
        .resolve(LoadMode::RefreshIfNeeded, cancel)
        .await;
        let selected = resolution
            .credential
            .ok_or_else(|| ProviderError::Unauthorized("no host credential resolved for the gateway".to_owned()))?;
        Ok(selected)
    }

    async fn resolve(&self) -> Result<ResolvedAuthority, ProviderError> {
        let selected = self.selected(&self.cancel).await?;
        let now = UnixMillis::from_system_time(self.clock.now())
            .ok_or_else(|| ProviderError::Unauthorized("the host clock cannot validate authority".to_owned()))?;
        let generation = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        ResolvedAuthority::from_selected(selected, generation, now)
    }
}

#[async_trait]
impl HostProviderBackend for NativeCredentialProvider {
    async fn model_catalog(&self) -> Result<Vec<trogonai_harness_gateway::CatalogEntry>, ProviderError> {
        self.authorize_destination(&GatewayEndpoint::production().models_url(), false)?;
        let authority = self.resolve().await?;
        authority.provider(self.http.clone()).model_catalog().await
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        self.authorize_destination(&GatewayEndpoint::production().models_url(), false)?;
        let authority = self.resolve().await?;
        let _binding = (
            authority.account.as_ref(),
            authority.generation,
            authority.refresh_after,
        );
        StreamProvider::models(&authority.provider(self.http.clone())).await
    }

    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        self.authorize_destination(&GatewayEndpoint::production().language_model_url(), false)?;
        let authority = self.resolve().await?;
        let _binding = (
            authority.account.as_ref(),
            authority.generation,
            authority.refresh_after,
        );
        authority
            .streaming(
                self.http.clone(),
                Arc::clone(&self.clock),
                Arc::clone(&self.timer),
                self.cancel.clone(),
            )
            .stream_admitted(request, admission)
            .await
    }
}

#[async_trait]
impl crate::usage_http::UsageAuthority for NativeCredentialProvider {
    async fn resolve(&self, cancel: &CancelToken) -> Result<SelectedCredential, trogonai_harness_host::HttpError> {
        let selected = self
            .selected(cancel)
            .await
            .map_err(|_| trogonai_harness_host::HttpError::Cancelled)?;
        let now = UnixMillis::from_system_time(self.clock.now()).ok_or(trogonai_harness_host::HttpError::Cancelled)?;
        if selected.needs_refresh_at(now) {
            return Err(trogonai_harness_host::HttpError::Cancelled);
        }
        Ok(selected)
    }
}

#[cfg(test)]
mod tests;
