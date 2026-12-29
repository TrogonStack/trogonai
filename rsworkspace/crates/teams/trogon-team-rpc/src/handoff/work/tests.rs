#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use buffa::Message;
use chrono::Utc;
use trogon_decider_runtime::{
    AppendFailure, AppendStreamRequest, AppendStreamResponse, Event, ReadFrom, ReadStreamRequest, ReadStreamResponse,
    StreamAppend, StreamEvent, StreamPosition, StreamRead, StreamWritePrecondition,
};
use trogon_team::{Budget, CapabilityId, RoleId};
use trogon_team_nats::WorkApi;
use trogon_team_service::TeamServiceError as Error;
use trogonai_proto::teams as wire;

use super::{Context, MAX_LEASE_MS, RoleAssignment, dispatch};

#[derive(Clone, Default)]
struct MemoryStore {
    streams: Arc<Mutex<HashMap<String, Vec<Event>>>>,
}

#[derive(Debug, thiserror::Error)]
enum MemoryAppendError {
    #[error("write conflict")]
    WriteConflict,
    #[error("empty append without position")]
    EmptyAppendWithoutPosition,
}

impl MemoryStore {
    fn new() -> Self {
        Self::default()
    }
}

impl<StreamId> StreamRead<StreamId> for MemoryStore
where
    StreamId: AsRef<str> + ToString + Send + Sync + ?Sized,
{
    type Error = std::convert::Infallible;

    async fn read_stream(&self, request: ReadStreamRequest<'_, StreamId>) -> Result<ReadStreamResponse, Self::Error> {
        let from_sequence = match request.from {
            ReadFrom::Beginning => 1,
            ReadFrom::Position(position) => position.as_u64(),
        };
        let events = self
            .streams
            .lock()
            .expect("poisoned")
            .get(request.stream_id.as_ref())
            .cloned()
            .unwrap_or_default();
        let current_position = StreamPosition::try_new(events.len() as u64).ok();
        let recorded_at = Utc::now();
        let mut matched = Vec::new();
        for (index, event) in events.into_iter().enumerate() {
            let sequence = index as u64 + 1;
            if sequence < from_sequence {
                continue;
            }
            matched.push(StreamEvent {
                stream_id: request.stream_id.to_string(),
                event,
                stream_position: StreamPosition::try_new(sequence).expect("sequence"),
                recorded_at,
            });
        }
        Ok(ReadStreamResponse {
            current_position,
            events: matched,
        })
    }
}

impl<StreamId> StreamAppend<StreamId> for MemoryStore
where
    StreamId: AsRef<str> + ToString + Send + Sync + ?Sized,
{
    type Error = MemoryAppendError;

    async fn append_stream(
        &self,
        request: AppendStreamRequest<'_, StreamId>,
    ) -> Result<AppendStreamResponse, Self::Error> {
        let stream_id = request.stream_id.as_ref();
        let mut streams = self.streams.lock().expect("poisoned");
        let stored = streams.entry(stream_id.to_string()).or_default();
        let current_position = StreamPosition::try_new(stored.len() as u64).ok();
        let satisfied = match request.stream_write_precondition {
            StreamWritePrecondition::Any => true,
            StreamWritePrecondition::StreamExists => current_position.is_some(),
            StreamWritePrecondition::NoStream => current_position.is_none(),
            StreamWritePrecondition::At(expected) => current_position == Some(expected),
        };
        if !satisfied {
            return Err(MemoryAppendError::WriteConflict);
        }
        if request.events.is_empty() && current_position.is_none() {
            return Err(MemoryAppendError::EmptyAppendWithoutPosition);
        }
        stored.extend(request.events);
        Ok(AppendStreamResponse {
            stream_position: StreamPosition::try_new(stored.len() as u64).expect("position"),
        })
    }

    fn classify_append_failure(&self, error: &Self::Error) -> AppendFailure {
        match error {
            MemoryAppendError::WriteConflict => AppendFailure::WriteConflict,
            MemoryAppendError::EmptyAppendWithoutPosition => AppendFailure::Fatal,
        }
    }
}

fn project() -> wire::ProjectId {
    wire::ProjectId { value: "shop".into() }
}

fn human(now: u64) -> Context {
    Context::admin("tenant", &project(), "checkout", now)
}

fn agent(now: u64) -> Context {
    agent_until(now, now.saturating_add(MAX_LEASE_MS))
}

fn agent_until(now: u64, expires_at: u64) -> Context {
    Context::agent_for_peer(
        &RoleAssignment {
            tenant_id: "tenant".into(),
            team_id: "checkout".into(),
            project_id: "shop".into(),
            agent_id: "kit".into(),
            agent_revision: 1,
            roles: vec!["tester".into()],
            capabilities: vec!["payments.test".into()],
            claim_capacity: 20,
            expires_at,
        },
        &project(),
        now,
        &"a".repeat(64),
        1,
        trogon_team::Budget::new(0),
    )
    .unwrap()
}

fn team() -> wire::TeamId {
    wire::TeamId {
        value: Some("checkout".into()),
    }
}

fn offer_body() -> Vec<u8> {
    wire::OfferWorkRequest {
        project_id: project().into(),
        team_id: team().into(),
        task_id: Some("verify-retry".into()),
        offer_id: Some("offer-1".into()),
        role_id: Some("tester".into()),
        correlation_id: Some("corr-1".into()),
        evidence_ref: Some("ev-1".into()),
        required_capabilities: vec!["payments.test".into()],
        budget: Some(10),
    }
    .encode_to_vec()
}

fn claim_body(revision: u64) -> Vec<u8> {
    wire::ClaimWorkRequest {
        project_id: project().into(),
        team_id: team().into(),
        task_id: Some("verify-retry".into()),
        expected_revision: Some(revision),
        role_id: Some("tester".into()),
        budget: Some(5),
    }
    .encode_to_vec()
}

fn get_body() -> Vec<u8> {
    wire::GetWorkRequest {
        project_id: project().into(),
        team_id: team().into(),
        task_id: Some("verify-retry".into()),
    }
    .encode_to_vec()
}

fn decode_offer(bytes: &[u8]) -> wire::OfferWorkResponse {
    wire::OfferWorkResponse::decode_from_slice(bytes).unwrap()
}

fn decode_claim(bytes: &[u8]) -> wire::ClaimWorkResponse {
    wire::ClaimWorkResponse::decode_from_slice(bytes).unwrap()
}

fn decode_get(bytes: &[u8]) -> wire::GetWorkResponse {
    wire::GetWorkResponse::decode_from_slice(bytes).unwrap()
}

fn decode_complete(bytes: &[u8]) -> wire::CompleteWorkResponse {
    wire::CompleteWorkResponse::decode_from_slice(bytes).unwrap()
}

fn decode_cancel(bytes: &[u8]) -> wire::CancelWorkResponse {
    wire::CancelWorkResponse::decode_from_slice(bytes).unwrap()
}

#[tokio::test]
async fn human_offer_agent_claim_renew_complete_and_human_cancel() {
    let api = WorkApi::new(MemoryStore::new());

    let offered = dispatch(&api, &human(100), "OfferWork", &offer_body()).await.unwrap();
    let offered = decode_offer(&offered).work.into_option().unwrap();
    assert_eq!(offered.status.as_deref(), Some("offered"));
    assert_eq!(offered.revision, Some(1));
    assert_eq!(offered.offer_budget, Some(10));
    assert!(offered.fencing_token.is_none());

    assert!(matches!(
        dispatch(&api, &agent(100), "OfferWork", &offer_body()).await,
        Err(Error::Denied)
    ));
    assert!(matches!(
        dispatch(&api, &human(100), "ClaimWork", &claim_body(1)).await,
        Err(Error::Denied)
    ));

    let claimed = dispatch(&api, &agent_until(100, 200), "ClaimWork", &claim_body(1))
        .await
        .unwrap();
    let claimed = decode_claim(&claimed).work.into_option().unwrap();
    assert_eq!(claimed.status.as_deref(), Some("claimed"));
    assert_eq!(claimed.revision, Some(2));
    assert_eq!(claimed.fencing_token, Some(1));
    assert_eq!(claimed.holder_id.as_deref(), Some("kit"));
    assert_eq!(claimed.claim_budget, Some(5));
    assert_eq!(claimed.claim_expires_at_ms, Some(200));

    let renewed = dispatch(
        &api,
        &agent_until(150, 300),
        "RenewWork",
        &wire::RenewWorkRequest {
            project_id: project().into(),
            team_id: team().into(),
            task_id: Some("verify-retry".into()),
            expected_revision: Some(2),
            fencing_token: Some(1),
        }
        .encode_to_vec(),
    )
    .await
    .unwrap();
    let renewed = wire::RenewWorkResponse::decode_from_slice(&renewed)
        .unwrap()
        .work
        .into_option()
        .unwrap();
    assert_eq!(renewed.status.as_deref(), Some("claimed"));
    assert_eq!(renewed.revision, Some(3));
    assert_eq!(renewed.fencing_token, Some(1));
    assert_eq!(renewed.claim_expires_at_ms, Some(300));

    let completed = dispatch(
        &api,
        &agent_until(180, 300),
        "CompleteWork",
        &wire::CompleteWorkRequest {
            project_id: project().into(),
            team_id: team().into(),
            task_id: Some("verify-retry".into()),
            expected_revision: Some(3),
            fencing_token: Some(1),
            result_id: Some("result-1".into()),
            correlation_id: Some("corr-result".into()),
            evidence_ref: Some("ev-result".into()),
        }
        .encode_to_vec(),
    )
    .await
    .unwrap();
    let completed = decode_complete(&completed).work.into_option().unwrap();
    assert_eq!(completed.status.as_deref(), Some("completed"));
    assert_eq!(completed.result_id.as_deref(), Some("result-1"));
    assert_eq!(completed.fencing_token, Some(1));
    assert_eq!(completed.required_capabilities, vec!["payments.test".to_owned()]);
    assert_eq!(completed.offer_budget, Some(10));
}

#[tokio::test]
async fn rejects_foreign_scope_missing_role_and_unbounded_lease_clamp() {
    let api = WorkApi::new(MemoryStore::new());
    dispatch(&api, &human(100), "OfferWork", &offer_body()).await.unwrap();

    let foreign = wire::ClaimWorkRequest {
        project_id: wire::ProjectId { value: "other".into() }.into(),
        team_id: team().into(),
        task_id: Some("verify-retry".into()),
        expected_revision: Some(1),
        role_id: Some("tester".into()),
        budget: Some(5),
    }
    .encode_to_vec();
    assert!(matches!(
        dispatch(&api, &agent(100), "ClaimWork", &foreign).await,
        Err(Error::Denied)
    ));

    let mut ineligible = agent(100);
    if let Context::Agent { eligibility, .. } = &mut ineligible {
        eligibility.live_roles = [RoleId::new("reviewer").unwrap()].into();
    }
    assert!(matches!(
        dispatch(&api, &ineligible, "ClaimWork", &claim_body(1)).await,
        Err(Error::Denied)
    ));

    let claimed = dispatch(
        &api,
        &agent_until(100, 100 + MAX_LEASE_MS * 2),
        "ClaimWork",
        &claim_body(1),
    )
    .await
    .unwrap();
    let claimed = decode_claim(&claimed).work.into_option().unwrap();
    assert_eq!(claimed.status.as_deref(), Some("claimed"));
    assert_eq!(claimed.fencing_token, Some(1));
    assert_eq!(claimed.claim_expires_at_ms, Some(100 + MAX_LEASE_MS));
}

#[tokio::test]
async fn human_cancels_offer_and_claimed_work_with_fence() {
    let api = WorkApi::new(MemoryStore::new());
    dispatch(&api, &human(1), "OfferWork", &offer_body()).await.unwrap();

    let cancelled = dispatch(
        &api,
        &human(2),
        "CancelWork",
        &wire::CancelWorkRequest {
            project_id: project().into(),
            team_id: team().into(),
            task_id: Some("verify-retry".into()),
            expected_revision: Some(1),
            fencing_token: None,
        }
        .encode_to_vec(),
    )
    .await
    .unwrap();
    let cancelled = decode_cancel(&cancelled).work.into_option().unwrap();
    assert_eq!(cancelled.status.as_deref(), Some("cancelled"));
    assert!(cancelled.fencing_token.is_none());

    let api = WorkApi::new(MemoryStore::new());
    dispatch(&api, &human(100), "OfferWork", &offer_body()).await.unwrap();
    dispatch(&api, &agent(100), "ClaimWork", &claim_body(1)).await.unwrap();

    assert!(matches!(
        dispatch(
            &api,
            &agent(120),
            "CancelWork",
            &wire::CancelWorkRequest {
                project_id: project().into(),
                team_id: team().into(),
                task_id: Some("verify-retry".into()),
                expected_revision: Some(2),
                fencing_token: Some(1),
            }
            .encode_to_vec(),
        )
        .await,
        Err(Error::Denied)
    ));

    let cancelled = dispatch(
        &api,
        &human(120),
        "CancelWork",
        &wire::CancelWorkRequest {
            project_id: project().into(),
            team_id: team().into(),
            task_id: Some("verify-retry".into()),
            expected_revision: Some(2),
            fencing_token: Some(1),
        }
        .encode_to_vec(),
    )
    .await
    .unwrap();
    let cancelled = decode_cancel(&cancelled).work.into_option().unwrap();
    assert_eq!(cancelled.status.as_deref(), Some("cancelled"));
    assert_eq!(cancelled.fencing_token, Some(1));
    assert_eq!(cancelled.holder_id.as_deref(), Some("kit"));
}

#[tokio::test]
async fn get_is_shared_and_stale_fence_is_rejected() {
    let api = WorkApi::new(MemoryStore::new());
    dispatch(&api, &human(100), "OfferWork", &offer_body()).await.unwrap();
    dispatch(&api, &agent(100), "ClaimWork", &claim_body(1)).await.unwrap();

    let human_view = decode_get(&dispatch(&api, &human(150), "GetWork", &get_body()).await.unwrap())
        .work
        .into_option()
        .unwrap();
    let agent_view = decode_get(&dispatch(&api, &agent(150), "GetWork", &get_body()).await.unwrap())
        .work
        .into_option()
        .unwrap();
    assert_eq!(human_view.status.as_deref(), Some("claimed"));
    assert_eq!(agent_view.fencing_token, human_view.fencing_token);
    assert_eq!(human_view.acting_agent_id, None);
    assert_eq!(agent_view.acting_agent_id.as_deref(), Some("kit"));

    assert!(matches!(
        dispatch(
            &api,
            &agent(150),
            "CompleteWork",
            &wire::CompleteWorkRequest {
                project_id: project().into(),
                team_id: team().into(),
                task_id: Some("verify-retry".into()),
                expected_revision: Some(2),
                fencing_token: Some(99),
                result_id: Some("late".into()),
                correlation_id: Some("corr-late".into()),
                evidence_ref: Some("ev-late".into()),
            }
            .encode_to_vec(),
        )
        .await,
        Err(Error::Conflict)
    ));

    let mut under_budget = agent(150);
    if let Context::Agent { eligibility, .. } = &mut under_budget {
        eligibility.capacity = Budget::new(4);
    }
    assert!(matches!(
        dispatch(
            &api,
            &under_budget,
            "CompleteWork",
            &wire::CompleteWorkRequest {
                project_id: project().into(),
                team_id: team().into(),
                task_id: Some("verify-retry".into()),
                expected_revision: Some(2),
                fencing_token: Some(1),
                result_id: Some("result-1".into()),
                correlation_id: Some("corr-result".into()),
                evidence_ref: Some("ev-result".into()),
            }
            .encode_to_vec(),
        )
        .await,
        Err(Error::Denied)
    ));

    let mut missing_capability = agent(150);
    if let Context::Agent { eligibility, .. } = &mut missing_capability {
        eligibility.capabilities = [CapabilityId::new("other").unwrap()].into();
    }
    assert!(matches!(
        dispatch(
            &api,
            &missing_capability,
            "CompleteWork",
            &wire::CompleteWorkRequest {
                project_id: project().into(),
                team_id: team().into(),
                task_id: Some("verify-retry".into()),
                expected_revision: Some(2),
                fencing_token: Some(1),
                result_id: Some("result-1".into()),
                correlation_id: Some("corr-result".into()),
                evidence_ref: Some("ev-result".into()),
            }
            .encode_to_vec(),
        )
        .await,
        Err(Error::Denied)
    ));
}

#[tokio::test]
async fn invalid_offer_identifiers_never_create_a_task() {
    let api = WorkApi::new(MemoryStore::new());
    let offer = wire::OfferWorkRequest::decode_from_slice(&offer_body()).unwrap();
    for invalid in [
        wire::OfferWorkRequest {
            task_id: Some(" ".into()),
            ..offer.clone()
        },
        wire::OfferWorkRequest {
            evidence_ref: Some("x".repeat(129)),
            ..offer.clone()
        },
        wire::OfferWorkRequest {
            required_capabilities: vec!["a".into(), "a".into()],
            ..offer.clone()
        },
        wire::OfferWorkRequest {
            required_capabilities: vec!["a\nb".into()],
            ..offer
        },
    ] {
        assert!(matches!(
            dispatch(&api, &human(100), "OfferWork", &invalid.encode_to_vec()).await,
            Err(Error::InvalidInput)
        ));
    }
    let accepted = dispatch(&api, &human(100), "OfferWork", &offer_body()).await.unwrap();
    assert_eq!(decode_offer(&accepted).work.revision, Some(1));
}

#[tokio::test]
async fn completion_trace_requires_a_committed_result_and_skips_exact_replays() {
    use trogon_std::log_capture::{CapturedEvents, LevelFilter};
    let capture = CapturedEvents::new();
    let _guard = capture.install(LevelFilter::INFO);
    let api = WorkApi::new(MemoryStore::new());
    dispatch(&api, &human(100), "OfferWork", &offer_body()).await.unwrap();
    dispatch(&api, &agent(100), "ClaimWork", &claim_body(1)).await.unwrap();
    let body = |fence| {
        wire::CompleteWorkRequest {
            project_id: project().into(),
            team_id: team().into(),
            task_id: Some("verify-retry".into()),
            expected_revision: Some(2),
            fencing_token: Some(fence),
            result_id: Some("private-result".into()),
            correlation_id: Some("private-correlation".into()),
            evidence_ref: Some("private-evidence".into()),
        }
        .encode_to_vec()
    };
    let confirmations = || {
        capture
            .at(tracing::Level::INFO)
            .into_iter()
            .filter(|e| e.field("trogonai.peer.stage").is_some())
            .collect::<Vec<_>>()
    };
    assert!(dispatch(&api, &agent(120), "CompleteWork", &body(2)).await.is_err());
    assert!(confirmations().is_empty());
    for _ in 0..2 {
        dispatch(&api, &agent(120), "CompleteWork", &body(1)).await.unwrap();
        let events = confirmations();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].field("trogonai.peer.stage"), Some("work_completed"));
        let fields = format!("{events:?}");
        assert!(!fields.contains("private-") && !fields.contains("verify-retry"));
    }
}
