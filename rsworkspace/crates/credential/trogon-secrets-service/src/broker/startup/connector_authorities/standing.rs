use std::sync::Arc;

use async_nats::jetstream::{self, Context, kv, stream};
use serde::Deserialize;
use trogon_connector_control::provider_account_claims::ProviderAccountClaimStore;
use trogon_connector_control::runtime::ConnectorRuntime;
use trogon_decider_nats::{SubjectScope, require_protected_history};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ConnectionRef, ConnectorReleaseRef, ProviderAppRef,
};

use super::{ConnectorAuthoritiesError, HistoryLocation, open_history};
use crate::broker::admission::{
    AccountClaimObservation, AccountClaimQuery, AccountClaimSource, AdmissionError, AppObservation, ConnectionHistory,
    ConnectionObservation, ConnectorRuntimeHistory, ProviderAccountClaimHistory, ReleaseObservation,
};

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ConnectorHistoryLocation {
    events_stream: String,
    snapshots_bucket: String,
    projections_bucket: String,
    catalog_prefix: String,
    app_prefix: String,
    connection_prefix: String,
}

impl ConnectorHistoryLocation {
    pub(super) fn shares_attempt_storage(&self, attempts: &HistoryLocation) -> bool {
        self.events_stream == attempts.events_stream
            || self.snapshots_bucket == attempts.snapshots_bucket
            || self.projections_bucket == attempts.snapshots_bucket
    }

    pub(super) async fn open_runtime(&self, js: &Context) -> Result<ConnectorRuntime, ConnectorAuthoritiesError> {
        let (events, snapshots) = open_history(js, &self.events_stream, &self.snapshots_bucket).await?;
        require_local_history(&events)?;
        let projections = js
            .get_key_value(&self.projections_bucket)
            .await
            .map_err(ConnectorAuthoritiesError::Projections)?;
        Ok(ConnectorRuntime::new(
            js.clone(),
            events,
            snapshots,
            projections,
            self.catalog_prefix.as_str(),
            self.app_prefix.as_str(),
            self.connection_prefix.as_str(),
        )?)
    }
}

#[derive(Clone, Default)]
pub(super) struct NativeConnectorHistory(Option<Arc<ConnectorRuntimeHistory>>);

impl NativeConnectorHistory {
    pub(super) async fn open(
        js: &Context,
        location: ConnectorHistoryLocation,
    ) -> Result<Self, ConnectorAuthoritiesError> {
        Ok(Self(Some(Arc::new(ConnectorRuntimeHistory::new(
            location.open_runtime(js).await?,
        )))))
    }

    pub(super) fn history(&self) -> Result<&ConnectorRuntimeHistory, AdmissionError> {
        self.0.as_deref().ok_or(AdmissionError::Unavailable)
    }
}

impl ConnectionHistory for NativeConnectorHistory {
    async fn connection(&self, reference: &ConnectionRef) -> Result<ConnectionObservation, AdmissionError> {
        self.history()?.connection(reference).await
    }

    async fn release(&self, reference: &ConnectorReleaseRef) -> Result<ReleaseObservation, AdmissionError> {
        self.history()?.release(reference).await
    }

    async fn app(&self, reference: &ProviderAppRef) -> Result<AppObservation, AdmissionError> {
        self.history()?.app(reference).await
    }
}

impl crate::broker_material::RefreshAppSource for NativeConnectorHistory {
    async fn app(
        &self,
        reference: &ProviderAppRef,
    ) -> Result<crate::broker_material::RefreshAppFacts, crate::broker_material::RefreshProfileError> {
        let history = self
            .history()
            .map_err(|_| crate::broker_material::RefreshProfileError::Unavailable)?;
        crate::broker_material::RefreshAppSource::app(history, reference).await
    }
}

struct AccountClaimHistoryLocation {
    js: jetstream::Context,
    events: stream::Stream,
    snapshots: kv::Store,
    prefix: String,
}

#[derive(Default)]
pub(super) struct NativeAccountClaims(Option<Box<AccountClaimHistoryLocation>>);

impl NativeAccountClaims {
    pub(super) async fn open(js: &Context, location: HistoryLocation) -> Result<Self, ConnectorAuthoritiesError> {
        let (events, snapshots) = location.open(js).await?;
        require_local_history(&events)?;
        let config = &events.cached_info().config;
        require_protected_history(config).map_err(ConnectorAuthoritiesError::AccountClaimHistory)?;
        let scope =
            SubjectScope::new(&location.subject_prefix).map_err(ConnectorAuthoritiesError::AccountClaimScope)?;
        if !config.subjects.contains(&scope.pattern()) {
            return Err(ConnectorAuthoritiesError::AccountClaimSubjects);
        }
        Ok(Self(Some(Box::new(AccountClaimHistoryLocation {
            js: js.clone(),
            events,
            snapshots,
            prefix: location.subject_prefix,
        }))))
    }

    pub(super) fn for_project(
        &self,
        parent: &trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ProjectResourceParent,
    ) -> Result<ProviderAccountClaimStore, AdmissionError> {
        let history = self.0.as_ref().ok_or(AdmissionError::Unavailable)?;
        ProviderAccountClaimStore::new(
            history.js.clone(),
            history.events.clone(),
            history.snapshots.clone(),
            history.prefix.as_str(),
            parent,
        )
        .map_err(|_| AdmissionError::Unavailable)
    }
}

impl AccountClaimSource for NativeAccountClaims {
    async fn claim(&self, query: AccountClaimQuery) -> Result<AccountClaimObservation, AdmissionError> {
        let parent = query
            .connection_ref
            .resource_parent
            .as_option()
            .ok_or(AdmissionError::Denied("connection parent"))?;
        let store = self.for_project(parent)?;
        ProviderAccountClaimHistory::new(store).claim(query).await
    }
}

pub(super) fn require_local_history(events: &stream::Stream) -> Result<(), ConnectorAuthoritiesError> {
    let config = &events.cached_info().config;
    if config.mirror.is_some()
        || config.sources.as_ref().is_some_and(|sources| !sources.is_empty())
        || config.republish.is_some()
    {
        return Err(ConnectorAuthoritiesError::ConnectorHistorySources);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
