mod spend_pair_tests;

use super::assistant_outcome_tests::outcome_writer;
use super::assistant_starts_tests::append;
use super::assistant_writer_tests::{command, seed_ready};
use super::inspection_tests::{HeadChange, StaleHead};
use super::*;
use std::collections::BTreeMap;
use trogon_decider_runtime::StreamPosition;
use trogon_session_store::{
    AssistantOutcomeCommand::{Complete, Fail},
    SessionError, SessionSpend,
};
use wire::content_block::Kind;

struct SpendFixture {
    harness: Harness,
    key: SessionKey,
    pinned: wire::Digest,
    runtime: SessionRuntime<NativeStore, FixtureAdmission, FixtureCodec>,
}

impl SpendFixture {
    async fn ready() -> Self {
        let harness = Harness::new().await;
        let key = key("child");
        let session = started("child", b"original plan");
        let pinned = session.execution_plan.plan_digest.as_option().unwrap().clone();
        seed_ready(&harness, &key, &session).await;
        let runtime = harness.runtime();
        Self {
            harness,
            key,
            pinned,
            runtime,
        }
    }

    async fn start(&self, turn: &str) -> wire::StartAssistantMessage {
        let mut start = command();
        start.turn_id = turn.into();
        self.runtime
            .start_assistant_message(
                &caller(),
                &self.key,
                "attempt-one",
                &self.pinned,
                &start.encode_to_vec(),
            )
            .await
            .unwrap();
        start
    }

    fn completion_bytes(start: &wire::StartAssistantMessage, usage: Option<wire::TokenUsage>) -> Vec<u8> {
        let mut message = wire::CanonicalMessage {
            message_id: start.message_id.clone(),
            role: wire::MessageRole::Assistant.into(),
            model: Some(start.model.clone()),
            content: vec![wire::ContentBlock {
                kind: Some(Kind::Text("answer".into())),
                ..Default::default()
            }],
            created_at: buffa_types::google::protobuf::Timestamp {
                seconds: 10,
                ..Default::default()
            }
            .into(),
            ..Default::default()
        };
        if let Some(usage) = usage {
            message.usage = usage.into();
        }
        wire::CompleteAssistantMessage {
            session_id: start.session_id.clone(),
            turn_id: start.turn_id.clone(),
            finish_reason: wire::FinishReason::EndTurn.into(),
            message: message.into(),
            ..Default::default()
        }
        .encode_to_vec()
    }

    async fn complete(
        &self,
        start: &wire::StartAssistantMessage,
        usage: Option<wire::TokenUsage>,
    ) -> (StreamPosition, Vec<u8>) {
        let bytes = Self::completion_bytes(start, usage);
        let position = self
            .runtime
            .record_assistant_outcome(
                &outcome_writer(),
                &self.key,
                "attempt-one",
                &self.pinned,
                Complete(&bytes),
            )
            .await
            .unwrap();
        (position, bytes)
    }

    async fn fail(&self, start: &wire::StartAssistantMessage, usage: Option<wire::TokenUsage>) -> StreamPosition {
        let mut failure = wire::FailAssistantMessage {
            session_id: start.session_id.clone(),
            turn_id: start.turn_id.clone(),
            message_id: start.message_id.clone(),
            reason: wire::AssistantMessageFailureReason::Error.into(),
            ..Default::default()
        };
        if let Some(usage) = usage {
            failure.usage = usage.into();
        }
        self.runtime
            .record_assistant_outcome(
                &outcome_writer(),
                &self.key,
                "attempt-one",
                &self.pinned,
                Fail(&failure.encode_to_vec()),
            )
            .await
            .unwrap()
    }

    async fn spend(&self) -> Result<Option<SessionSpend>, SessionError> {
        self.runtime.inspect_spend(&caller(), &self.key, &self.pinned).await
    }
}

fn priced(amount_micros: i64, currency: &str) -> wire::TokenUsage {
    let mut usage = wire::TokenUsage::default().with_input_tokens(1);
    let cost = usage.cost.get_or_insert_default();
    cost.amount_micros = amount_micros;
    cost.currency_code = currency.into();
    usage
}

fn usd(map: &BTreeMap<String, i128>) -> Option<i128> {
    map.get("USD").copied()
}

#[tokio::test]
async fn inspect_spend_sums_authorized_completed_and_failed_terminal_amounts() {
    let fixture = SpendFixture::ready().await;
    let empty = fixture.spend().await.unwrap().unwrap();
    assert!(empty.totals_micros().is_empty());
    assert_eq!(empty.unpriced_count(), 0);
    assert_eq!(empty.partial_count(), 0);
    assert_eq!(empty.anomaly_count(), 0);
    assert_eq!(empty.unresolved_count(), 0);

    let completed = fixture.start("turn-complete").await;
    let failed = fixture.start("turn-failed").await;
    fixture.start("turn-open").await;

    let open_only = fixture.spend().await.unwrap().unwrap();
    assert!(open_only.totals_micros().is_empty());
    assert_eq!(open_only.unresolved_count(), 3);

    let (head, completed_bytes) = fixture.complete(&completed, Some(priced(1_250, "USD"))).await;
    let after_fail = fixture.fail(&failed, Some(priced(750, "USD"))).await;
    assert!(after_fail > head);

    let spend = fixture.spend().await.unwrap().unwrap();
    assert_eq!(spend.position(), after_fail);
    assert_eq!(usd(spend.totals_micros()), Some(2_000));
    assert_eq!(spend.unpriced_count(), 0);
    assert_eq!(spend.partial_count(), 0);
    assert_eq!(spend.anomaly_count(), 0);
    assert_eq!(spend.unresolved_count(), 1);

    let retry = fixture
        .runtime
        .record_assistant_outcome(
            &outcome_writer(),
            &fixture.key,
            "attempt-one",
            &fixture.pinned,
            Complete(&completed_bytes),
        )
        .await
        .unwrap();
    assert_eq!(retry, after_fail);
    let deduped = fixture.spend().await.unwrap().unwrap();
    assert_eq!(deduped.position(), after_fail);
    assert_eq!(usd(deduped.totals_micros()), Some(2_000));
    assert_eq!(deduped.unresolved_count(), 1);

    fixture
        .harness
        .append_lifecycle_fact(&fixture.key, &lifecycle_history_tests::ended("child", "attempt-one"))
        .await;
    let retired = fixture.spend().await.unwrap().unwrap();
    assert!(retired.position() > after_fail);
    assert_eq!(retired.totals_micros(), deduped.totals_micros());
    assert_eq!(retired.unresolved_count(), 1);
}

#[tokio::test]
async fn inspect_spend_keeps_absent_partial_and_zero_distinct() {
    let fixture = SpendFixture::ready().await;

    let absent = fixture.start("turn-absent").await;
    let zero = fixture.start("turn-zero").await;
    let partial = fixture.start("turn-partial").await;

    fixture.complete(&absent, None).await;
    fixture.complete(&zero, Some(priced(0, "USD"))).await;

    let mut partial_usage = priced(9_999, "USD");
    partial_usage.completeness = Some(wire::UsageCompleteness::Partial.into());
    fixture.fail(&partial, Some(partial_usage)).await;

    let spend = fixture.spend().await.unwrap().unwrap();
    assert_eq!(usd(spend.totals_micros()), Some(0));
    assert_eq!(spend.totals_micros().len(), 1);
    assert_eq!(spend.unpriced_count(), 1);
    assert_eq!(spend.partial_count(), 1);
    assert_eq!(spend.anomaly_count(), 0);
    assert_eq!(spend.unresolved_count(), 0);
}

#[tokio::test]
async fn inspect_spend_fail_closes_on_unspecified_completeness_or_invalid_currency() {
    let unspecified = SpendFixture::ready().await;
    let start = unspecified.start("turn-unspecified").await;
    let mut usage = priced(40, "USD");
    usage.completeness = Some(wire::UsageCompleteness::Unspecified.into());
    unspecified.complete(&start, Some(usage)).await;
    assert!(matches!(unspecified.spend().await, Err(SessionError::MalformedWire)));

    let invalid = SpendFixture::ready().await;
    let start = invalid.start("turn-invalid-currency").await;
    invalid.complete(&start, Some(priced(40, ""))).await;
    assert!(matches!(invalid.spend().await, Err(SessionError::MalformedWire)));
}

#[tokio::test]
async fn inspect_spend_counts_anomalies_without_replacing_first_totals() {
    let fixture = SpendFixture::ready().await;
    let start = fixture.start("turn-anomaly").await;
    let (head, _) = fixture.complete(&start, Some(priced(500, "USD"))).await;

    let failure = wire::AssistantMessageFailed {
        session_id: start.session_id.clone(),
        turn_id: start.turn_id.clone(),
        message_id: start.message_id.clone(),
        reason: wire::AssistantMessageFailureReason::Error.into(),
        usage: priced(9_000, "USD").into(),
        ..Default::default()
    };
    let event = fixture.harness.fact(&fixture.key, command_id(), 0, &failure).await;
    let after = append(
        &fixture.harness,
        &fixture.key,
        StreamWritePrecondition::At(head),
        vec![event],
    )
    .await;
    let StreamWritePrecondition::At(position) = after else {
        panic!("expected stream position after anomaly append");
    };

    let spend = fixture.spend().await.unwrap().unwrap();
    assert_eq!(spend.position(), position);
    assert_eq!(usd(spend.totals_micros()), Some(500));
    assert_eq!(spend.anomaly_count(), 1);
    assert_eq!(spend.unpriced_count(), 0);
    assert_eq!(spend.partial_count(), 0);
    assert_eq!(spend.unresolved_count(), 0);
}

#[tokio::test]
async fn inspect_spend_refuses_plan_mismatch_and_withdrawal() {
    let fixture = SpendFixture::ready().await;
    let start = fixture.start("turn-auth").await;
    fixture.complete(&start, Some(priced(10, "USD"))).await;

    assert!(
        fixture
            .runtime
            .inspect_spend(&caller(), &key("missing"), &fixture.pinned)
            .await
            .unwrap()
            .is_none()
    );
    let other = plan(b"other plan").plan_digest.as_option().unwrap().clone();
    assert!(
        fixture
            .runtime
            .inspect_spend(&caller(), &fixture.key, &other)
            .await
            .unwrap()
            .is_none()
    );

    fixture.harness.admission.withdrawn.send_replace(true);
    assert!(matches!(fixture.spend().await, Err(SessionError::Admission(_))));
    fixture.harness.admission.withdrawn.send_replace(false);

    fixture.harness.admission.plan_withdrawn.send_replace(true);
    assert!(matches!(fixture.spend().await, Err(SessionError::Admission(_))));
    fixture.harness.admission.plan_withdrawn.send_replace(false);

    fixture.harness.admission.deny_ready_plan.store(true, Ordering::SeqCst);
    assert!(matches!(fixture.spend().await, Err(SessionError::Admission(_))));
    fixture.harness.admission.deny_ready_plan.store(false, Ordering::SeqCst);

    let ok = fixture.spend().await.unwrap().unwrap();
    assert_eq!(usd(ok.totals_micros()), Some(10));
}

#[tokio::test]
async fn inspect_spend_returns_none_when_the_head_changes_before_reconfirm() {
    let fixture = SpendFixture::ready().await;
    let start = fixture.start("turn-stale").await;
    fixture.complete(&start, Some(priced(25, "USD"))).await;

    let runtime = SessionRuntime::new(
        Arc::new(StaleHead {
            harness: &fixture.harness,
            change: HeadChange::Missing,
        }),
        Arc::clone(&fixture.harness.admission),
        Arc::clone(&fixture.harness.codec),
    );
    assert!(
        runtime
            .inspect_spend(&caller(), &fixture.key, &fixture.pinned)
            .await
            .unwrap()
            .is_none()
    );
}
