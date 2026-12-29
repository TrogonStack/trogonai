use futures::StreamExt as _;
use trogon_decider_nats::JetStreamStore;
use trogon_decider_runtime::{
    AppendFailure, AppendStreamRequest, AppendStreamResponse, ReadFrom, ReadStreamRequest, ReadStreamResponse,
    StreamAppend, StreamRead,
};
use trogon_peer::{PeerHistory, PeerId, TenantId};
use trogon_peer_service::ScopedPeerStore;
use trogonai_proto::peers::v1alpha1::PeerEvent;

use super::constants::MAX_HISTORY_EVENTS;
use super::peer_enrolled_error::PeerEnrolledError;
use super::peer_history_error::PeerHistoryError;
use super::peer_subject_resolver::PeerSubjectResolver;
use super::profile::validate_history;

#[derive(Clone)]
pub struct PeerJetStreamStore {
    inner: JetStreamStore<PeerSubjectResolver>,
    tenant: TenantId,
}

impl PeerJetStreamStore {
    pub async fn open(
        context: async_nats::jetstream::Context,
        config: &super::peer_store_config::PeerStoreConfig,
    ) -> Result<Self, super::peer_store_error::PeerStoreError> {
        let inner = super::open_store::open_store(context, config).await?;
        let tenant = TenantId::new(inner.subject_resolver().tenant().as_str())?;
        Ok(Self { inner, tenant })
    }

    /// Bounded trusted-host replay of one peer's protected event history.
    pub async fn history(&self, peer: &PeerId) -> Result<PeerHistory, PeerHistoryError> {
        let read = self
            .read_stream_bounded(
                ReadStreamRequest {
                    stream_id: peer,
                    from: ReadFrom::Beginning,
                },
                MAX_HISTORY_EVENTS + 1,
            )
            .await
            .map_err(PeerHistoryError::Read)?;
        if read.events.len() as u64 > MAX_HISTORY_EVENTS {
            return Err(PeerHistoryError::Limit);
        }
        let validated_position = read.events.last().map(|event| event.stream_position);
        if validated_position != read.current_position {
            return Err(PeerHistoryError::Incomplete);
        }
        if read.events.is_empty() {
            return Ok(PeerHistory::initial());
        }
        let mut result = PeerHistory::initial();
        for event in &read.events {
            let decoded = event
                .decode::<PeerEvent>()
                .map_err(PeerHistoryError::Decode)?
                .into_decoded()
                .ok_or(PeerHistoryError::UnknownEvent)?;
            result = result.evolve(&decoded).map_err(PeerHistoryError::Evolve)?;
        }
        let identity = result.enrollment().ok_or(PeerHistoryError::Scope)?.identity();
        if identity.peer_id() != peer || identity.owner().tenant() != &self.tenant {
            return Err(PeerHistoryError::Scope);
        }
        Ok(result)
    }

    /// Enumerates enrolled peer identities under this tenant subject filter.
    ///
    /// Fails closed when more subjects exist than `limit`. Returned IDs are sorted.
    pub async fn enrolled(&self, limit: usize) -> Result<Vec<PeerId>, PeerEnrolledError> {
        let events = self.inner.events_stream();
        let current = events.get_info().await?;
        validate_history(&events.cached_info().config, &current.config)
            .map_err(|error| PeerEnrolledError::UnsafeHistory(Box::new(error)))?;
        let filter = format!(
            "{}.peer.v1.peer.*.events",
            self.inner.subject_resolver().tenant().as_str()
        );
        let mut subjects = events.info_with_subjects(filter).await?;
        let mut peers = Vec::new();
        while let Some(entry) = subjects.next().await {
            let (subject, _) = entry?;
            if peers.len() >= limit {
                return Err(PeerEnrolledError::Overflow);
            }
            let peer = self
                .inner
                .subject_resolver()
                .peer_from_subject(&subject)
                .map_err(|_| PeerEnrolledError::Subject)?;
            peers.push(peer);
        }
        peers.sort_by(|left, right| left.as_str().cmp(right.as_str()));
        Ok(peers)
    }
}

impl ScopedPeerStore for PeerJetStreamStore {
    fn tenant(&self) -> &TenantId {
        &self.tenant
    }
}

impl StreamRead<PeerId> for PeerJetStreamStore {
    type Error = <JetStreamStore<PeerSubjectResolver> as StreamRead<PeerId>>::Error;
    async fn read_stream(&self, request: ReadStreamRequest<'_, PeerId>) -> Result<ReadStreamResponse, Self::Error> {
        self.inner.read_stream(request).await
    }
    async fn read_stream_bounded(
        &self,
        request: ReadStreamRequest<'_, PeerId>,
        max: u64,
    ) -> Result<ReadStreamResponse, Self::Error> {
        self.inner.read_stream_bounded(request, max).await
    }
}

impl StreamAppend<PeerId> for PeerJetStreamStore {
    type Error = <JetStreamStore<PeerSubjectResolver> as StreamAppend<PeerId>>::Error;
    async fn append_stream(
        &self,
        request: AppendStreamRequest<'_, PeerId>,
    ) -> Result<AppendStreamResponse, Self::Error> {
        if !tracing::level_enabled!(tracing::Level::INFO) {
            return self.inner.append_stream(request).await;
        }
        let stages = request
            .events
            .iter()
            .filter_map(|event| crate::telemetry::peer_stage_for_event_type(&event.r#type))
            .collect::<Vec<_>>();
        let response = self.inner.append_stream(request).await?;
        for stage in stages {
            crate::telemetry::record_append_confirmed(stage);
        }
        Ok(response)
    }
    fn classify_append_failure(&self, error: &Self::Error) -> AppendFailure {
        self.inner.classify_append_failure(error)
    }
}
