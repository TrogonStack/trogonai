//! Exercise paired registry startup from unbound journal connections through
//! measured installation, signed Team input and the correlated return turn.
use super::*;
use crate::provider_connection::monitored_session_writer::{
    RegistryHandoffError, open_handoff_workers, run_journaled_registry_handoff_pair,
};
use crate::provider_connection::session_rpc::{RegistryHandoffRecipient, RegistryHandoffSender};
use futures_util::FutureExt as _;
use std::num::NonZeroU64;
use tokio_util::sync::CancellationToken;
use trogon_team_nats::{TeamRuntimeInventory, TrustedTeamSessionRuntime};

type Participant<'a> = (&'a ManagedSession, &'a Arc<Routes>, &'a TrustedTeamSessionRuntime, u64);

pub(super) async fn exchange(
    (lead, routes, lead_runtime, lead_revision): Participant<'_>,
    (reviewer, review_routes, review_runtime, review_revision): Participant<'_>,
    broker: &Broker,
    custody: &SessionCustody,
    model: &str,
    host: &Host,
) {
    let author = lead.verify(routes).await.unwrap();
    let review = reviewer.verify(review_routes).await.unwrap();
    let (sender, lead_config, (lead_provider, lead_transport), lead_pin) =
        registry_worker::prepare(lead, routes, broker, custody, model, "quinn", "checkout_lead").await;
    let (recipient, review_config, (review_provider, review_transport), review_pin) = registry_worker::prepare(
        reviewer,
        review_routes,
        broker,
        custody,
        model,
        "remy",
        "checkout_reviewer",
    )
    .await;
    let shutdown = CancellationToken::new();
    // Each refusal must be synchronous, before either restricted reader is polled.
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert!(matches!(
        Box::pin(open_handoff_workers(sender(), recipient(), &cancelled)).now_or_never(),
        Some(Ok(None))
    ));
    let mut mismatched = recipient();
    mismatched.inventory.plan_digest[0] ^= 1;
    assert!(matches!(
        Box::pin(open_handoff_workers(sender(), mismatched, &shutdown)).now_or_never(),
        Some(Err(RegistryHandoffError::Denied(_)))
    ));
    let mut shared = recipient();
    shared.outcome_writer = sender().outcome_writer;
    assert!(matches!(
        Box::pin(open_handoff_workers(sender(), shared, &shutdown)).now_or_never(),
        Some(Err(RegistryHandoffError::Pins))
    ));
    let mut crossed = recipient();
    crossed.ready = sender().ready;
    assert!(matches!(
        Box::pin(open_handoff_workers(sender(), crossed, &shutdown)).now_or_never(),
        Some(Err(RegistryHandoffError::Denied(_)))
    ));

    let mut sender = sender();
    let mut recipient = recipient();
    sender.turn_transport = Some(lead_transport);
    recipient.turn_transport = Some(review_transport);
    let (sender, recipient) = Box::pin(open_handoff_workers(sender, recipient, &shutdown))
        .await
        .unwrap()
        .unwrap();
    let sources = TeamRuntimeInventory::open(&lead.js).await.unwrap();
    let owner = broker.owner_config();
    let task = peer::assignment_text().await.unwrap();
    let lead_turn = lead_config.turn_id;
    let review_turn = review_config.turn_id;
    let assignment = DirectAssignment::for_session(review_runtime, "review-installed", task.clone())
        .unwrap()
        .when_enrolled();
    let reviewer_peer = assignment.recovery().reviewer().to_string();
    let sender_role = RegistryHandoffSender {
        rpc: &owner,
        review: lead_config,
        assignment,
        inventory: &sources,
        expected_revision: NonZeroU64::new(lead_revision).unwrap(),
    };
    let recipient_role = RegistryHandoffRecipient {
        rpc: &owner,
        review: review_config,
        assignment: PreissuedAssignment::SignedReview(ExpectedAssignment::for_session(lead_runtime).unwrap()),
        inventory: &sources,
        expected_revision: NonZeroU64::new(review_revision).unwrap(),
    };
    let observer = broker.service().await;
    let mut lead_prompts = observe_session_prompts(&observer, "checkout_lead", "session-quinn").await;
    let mut review_prompts = observe_prompts(&observer).await;
    let baseline = custody.audit.releases().len();
    let operate = async {
        let id = loop {
            let page = host.activity().await.unwrap();
            if let [entry] = page.entries.as_slice() {
                break entry.handoff_id.clone().unwrap();
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        let answer = host.pending_answer(&id, "security").await.unwrap();
        assert_eq!(custody.audit.releases().len(), baseline);
        host.submit_registry_answer(answer).await.unwrap();
        let prompt = check_review_prompt(&mut review_prompts, true).await;
        ensure_assigned_prompt(&prompt, &task).unwrap();
        assert_eq!(custody.audit.releases().len(), baseline);
        approvals::approve_exact_turn(broker, reviewer, review_routes, &review, review_turn, &prompt).await;
        let reply = review_provider
            .answer(review_turn, &review_pin, custody, &prompt)
            .await
            .unwrap();
        let response = check_review_prompt(&mut lead_prompts, false).await;
        ensure_assigned_prompt(&response, &reply).unwrap();
        let pending = pending_reply(host).await;
        assert_eq!(pending.reply_to.as_ref(), Some(&id));
        assert_eq!(custody.audit.releases().len(), baseline + 1);
        approvals::approve_exact_turn(broker, lead, routes, &author, lead_turn, &response).await;
        lead_provider
            .answer_as(lead_turn, &lead_pin, custody, &response, "session-quinn")
            .await
            .unwrap();
        (id, pending.handoff_id.unwrap())
    };
    let leases = broker.leases.as_ref().unwrap();
    let pair = leases.with_journal_connections(broker, false, async move |journals| {
        let result = Box::pin(run_journaled_registry_handoff_pair(
            journals,
            sender,
            sender_role,
            recipient,
            recipient_role,
            shutdown,
        ))
        .await;
        assert_eq!(result.unwrap(), Some(()));
    });
    let ((), (original, reply)) = tokio::join!(Box::pin(pair), Box::pin(operate));
    Host::verify_receipts(
        async_nats::jetstream::new(broker.service().await),
        &reviewer_peer,
        &original,
        &reply,
    )
    .await
    .unwrap();
    assert!(lead_pin.expected.get().is_some());
    assert!(review_pin.expected.get().is_some());
}
