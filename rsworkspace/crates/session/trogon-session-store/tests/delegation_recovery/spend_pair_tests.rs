use super::*;
use trogon_decider_runtime::StreamPosition;
use trogon_session_store::{AssistantOutcomeCommand::Complete, SessionError};

struct PairFixture {
    harness: Harness,
    first: SessionKey,
    first_pinned: wire::Digest,
    second: SessionKey,
    second_pinned: wire::Digest,
    runtime: SessionRuntime<NativeStore, FixtureAdmission, FixtureCodec>,
}

impl PairFixture {
    async fn ready() -> Self {
        let harness = Harness::new().await;
        let first = key("sender");
        let second = key("recipient");
        let first_session = started("sender", b"sender plan");
        let second_session = started("recipient", b"recipient plan");
        let first_pinned = first_session.execution_plan.plan_digest.as_option().unwrap().clone();
        let second_pinned = second_session.execution_plan.plan_digest.as_option().unwrap().clone();
        seed_ready(&harness, &first, &first_session).await;
        seed_ready(&harness, &second, &second_session).await;
        let runtime = harness.runtime();
        Self {
            harness,
            first,
            first_pinned,
            second,
            second_pinned,
            runtime,
        }
    }

    async fn charge(&self, key: &SessionKey, pinned: &wire::Digest, turn: &str, micros: i64) -> StreamPosition {
        let mut start = command();
        start.session_id = key.session_id().into();
        start.turn_id = turn.into();
        self.runtime
            .start_assistant_message(&caller(), key, "attempt-one", pinned, &start.encode_to_vec())
            .await
            .unwrap();
        let bytes = SpendFixture::completion_bytes(&start, Some(priced(micros, "USD")));
        self.runtime
            .record_assistant_outcome(&outcome_writer(), key, "attempt-one", pinned, Complete(&bytes))
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn inspect_spend_pair_returns_exact_positions_and_pricing_for_distinct_keys() {
    let fixture = PairFixture::ready().await;
    let first_head = fixture
        .charge(&fixture.first, &fixture.first_pinned, "turn-sender", 1_250)
        .await;
    let second_head = fixture
        .charge(&fixture.second, &fixture.second_pinned, "turn-recipient", 750)
        .await;

    let first = fixture
        .runtime
        .inspect_spend(&caller(), &fixture.first, &fixture.first_pinned)
        .await
        .unwrap()
        .unwrap();
    let second = fixture
        .runtime
        .inspect_spend(&caller(), &fixture.second, &fixture.second_pinned)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.position(), first_head);
    assert_eq!(second.position(), second_head);
    assert_eq!(usd(first.totals_micros()), Some(1_250));
    assert_eq!(usd(second.totals_micros()), Some(750));

    let sender = (&fixture.first, &fixture.first_pinned);
    let recipient = (&fixture.second, &fixture.second_pinned);
    let read = async |left, right| {
        fixture
            .runtime
            .inspect_spend_pair(&caller(), left, &fixture.runtime, right)
            .await
            .unwrap()
            .unwrap()
    };
    assert_eq!(read(sender, recipient).await, [first.clone(), second.clone()]);
    assert_eq!(read(recipient, sender).await, [second, first]);
}

#[tokio::test]
async fn inspect_spend_pair_rejects_duplicate_keys() {
    let fixture = PairFixture::ready().await;
    let sender = (&fixture.first, &fixture.first_pinned);
    assert!(matches!(
        fixture
            .runtime
            .inspect_spend_pair(&caller(), sender, &fixture.runtime, sender)
            .await,
        Err(SessionError::InvalidKey)
    ));
}

#[tokio::test]
async fn inspect_spend_pair_hides_first_when_second_is_missing_or_mismatched() {
    let fixture = PairFixture::ready().await;
    let sender = (&fixture.first, &fixture.first_pinned);
    let missing = key("missing");
    for other in [
        (&missing, &fixture.second_pinned),
        (&fixture.second, &fixture.first_pinned),
    ] {
        assert!(
            fixture
                .runtime
                .inspect_spend_pair(&caller(), sender, &fixture.runtime, other)
                .await
                .unwrap()
                .is_none()
        );
    }
}

#[tokio::test]
async fn inspect_spend_pair_uses_the_recipients_own_plan_authority() {
    let fixture = PairFixture::ready().await;
    let sender = (&fixture.first, &fixture.first_pinned);
    let recipient = (&fixture.second, &fixture.second_pinned);
    let authority = Arc::new(FixtureAdmission::default());
    let other = SessionRuntime::new(
        Arc::clone(&fixture.harness.store),
        Arc::clone(&authority),
        Arc::clone(&fixture.harness.codec),
    );
    let read = async || {
        fixture
            .runtime
            .inspect_spend_pair(&caller(), sender, &other, recipient)
            .await
    };
    authority.deny_ready_plan.store(true, Ordering::SeqCst);
    assert!(matches!(read().await, Err(SessionError::Admission(_))));
    authority.deny_ready_plan.store(false, Ordering::SeqCst);
    assert!(read().await.unwrap().is_some());
}

#[tokio::test]
async fn inspect_spend_pair_rechecks_each_head_before_returning_either_charge() {
    let fixture = PairFixture::ready().await;
    let sender = (&fixture.first, &fixture.first_pinned);
    let recipient = (&fixture.second, &fixture.second_pinned);
    for key in [&fixture.first, &fixture.second] {
        let changed = SessionRuntime::new(
            Arc::new(StaleHead {
                harness: &fixture.harness,
                change: HeadChange::MissingFor(key.clone()),
            }),
            Arc::clone(&fixture.harness.admission),
            Arc::clone(&fixture.harness.codec),
        );
        assert!(
            changed
                .inspect_spend_pair(&caller(), sender, &changed, recipient)
                .await
                .unwrap()
                .is_none()
        );
    }
}
