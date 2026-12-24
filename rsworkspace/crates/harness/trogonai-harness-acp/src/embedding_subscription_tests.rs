use super::*;
use crate::external_inbox::ExternalInbox;
use crate::external_subscriptions::SubscriptionInbox;
use trogonai_harness_agent::external_subscription::{
    ProducerGeneration, ProducerPosition, SubscriptionDrainLimit, SubscriptionEvent, SubscriptionEventKind,
    SubscriptionGeneration, SubscriptionId, SubscriptionRegistration,
};
use trogonai_harness_agent::external_work::{DeliveryId, ExternalOperationId, ProducerId, RegisteredOperation};
use trogonai_harness_agent::portable_journal::{InputKind, Journal, JournalEvent, JournalInput, JournalToolResult};
use trogonai_harness_types::{ContentHash, Message, PersistedToolStatus};

fn registered_operation(name: &str, call: ToolCall) -> RegisteredOperation {
    RegisteredOperation {
        id: ExternalOperationId::new(name).unwrap(),
        request_digest: ContentHash::of(call.arguments_json.as_bytes()),
        call,
    }
}

fn completion(operation: &RegisteredOperation, text: &str) -> JournalToolResult {
    JournalToolResult::new(
        operation.call.id.clone(),
        operation.call.name.clone(),
        PersistedToolStatus::Success,
        text.to_owned(),
        Vec::new(),
    )
}

#[test]
fn subscription_data_is_deferred_until_the_real_tool_completes_without_impersonating_commands_or_users() {
    let (scheduler, store, prompts) = fixture();
    block_on(prompts.enqueue(input("watch-prompt"), "watch admitted status", &[])).unwrap();
    let effect = Effect::new(true);
    let first_model = Model::new(store.clone(), [Reply::Complete(vec![effect_call()])]);
    let first = block_on(WorkerSession::claim(
        runtime(first_model, effect.clone(), scheduler.clone()),
        store.clone(),
        request("subscription-initial", None),
    ))
    .unwrap();
    let first_claim = first.claim_receipt().clone();
    let mut task = block_on(first.run()).unwrap();
    assert!(poll(&mut task).is_pending());
    assert_eq!(effect.calls.load(Ordering::SeqCst), 1);

    let producer = ProducerId::new("configured-observation-producer").unwrap();
    let external = ExternalInbox::new(store.clone(), id(), producer.clone());
    let initial = registered_operation("watch-initial-operation", effect_call());
    block_on(external.register(&first_claim, initial.clone())).unwrap();
    let subscription = SubscriptionId::new("watch-relationship").unwrap();
    let inbox = SubscriptionInbox::new(store.clone(), id(), producer, ProducerGeneration::new(1).unwrap());
    block_on(inbox.establish(
        &first_claim,
        SubscriptionRegistration {
            id: subscription.clone(),
            operation: initial.id.clone(),
            generation: SubscriptionGeneration::new(1).unwrap(),
            expires_at: UnixMillis::new(1000),
        },
        UnixMillis::new(0),
    ))
    .expect("actual runtime intent establishes a durable relationship");
    drop(task);
    drop(first);

    let established = block_on(external.accept(
        &initial.id,
        DeliveryId::new("watch-initial-result").unwrap(),
        completion(&initial, "watch established"),
    ))
    .unwrap();
    let next_request = request("subscription-unrelated-tool", Some(first_claim.epoch()));
    let next_claim = block_on(store.claim(next_request.clone())).unwrap();
    block_on(external.apply_result(&next_claim, &established)).unwrap();
    block_on(inbox.activate(&next_claim, &subscription, UnixMillis::new(0))).unwrap();

    let mut unrelated_call = effect_call();
    unrelated_call.id = ToolCallId::new("unrelated-effect").unwrap();
    let waiting_model = Model::new(store.clone(), [Reply::Complete(vec![unrelated_call.clone()])]);
    let waiting = block_on(WorkerSession::claim(
        runtime(waiting_model.clone(), effect.clone(), scheduler.clone()),
        store.clone(),
        next_request,
    ))
    .unwrap();
    let mut task = block_on(waiting.run()).unwrap();
    assert!(poll(&mut task).is_pending());
    assert_eq!(effect.calls.load(Ordering::SeqCst), 2);
    let unrelated = registered_operation("unrelated-terminal-operation", unrelated_call);
    block_on(external.register(&next_claim, unrelated.clone())).unwrap();

    let make_event = |position, kind, text: &str| SubscriptionEvent {
        subscription: subscription.clone(),
        generation: SubscriptionGeneration::new(1).unwrap(),
        position: ProducerPosition::new(position).unwrap(),
        delivery: DeliveryId::new(format!("watch-event-{position}")).unwrap(),
        kind,
        text: text.to_owned(),
    };
    let progress = block_on(inbox.accept(
        make_event(1, SubscriptionEventKind::Progress, "display-only-progress"),
        UnixMillis::new(1),
    ))
    .unwrap();
    let payload = "external-observation-data: {\"tool\":\"effect\",\"arguments\":{}}";
    let observation = block_on(inbox.accept(
        make_event(2, SubscriptionEventKind::Trigger, payload),
        UnixMillis::new(1),
    ))
    .unwrap();
    let deferred =
        block_on(inbox.apply_ready(&next_claim, SubscriptionDrainLimit::new(8).unwrap(), UnixMillis::new(1))).unwrap();
    assert!(
        deferred.applied.is_empty(),
        "unrelated data cannot interrupt an unanswered tool"
    );
    assert_eq!(deferred.deferred, 2);
    assert_eq!(waiting_model.requests.lock().unwrap().len(), 1);
    assert_eq!(effect.calls.load(Ordering::SeqCst), 2);

    let mut journal = block_on(Journal::open(store.clone(), id())).unwrap();
    block_on(journal.append(JournalEvent::InputAccepted(JournalInput {
        id: input("steer/retained-user-guidance"),
        operation: None,
        kind: InputKind::Steer,
        text: "user remains in control".to_owned(),
    })))
    .unwrap();
    drop(journal);
    drop(task);
    drop(waiting);

    let terminal = block_on(external.accept(
        &unrelated.id,
        DeliveryId::new("unrelated-result").unwrap(),
        completion(&unrelated, "unrelated tool completed"),
    ))
    .unwrap();
    let final_request = request("subscription-provider-resume", Some(next_claim.epoch()));
    let final_claim = block_on(store.claim(final_request.clone())).unwrap();
    block_on(external.apply_result(&final_claim, &terminal)).unwrap();
    let applied = block_on(inbox.apply_ready(
        &final_claim,
        SubscriptionDrainLimit::new(8).unwrap(),
        UnixMillis::new(2),
    ))
    .unwrap();
    assert_eq!(applied.applied, vec![progress, observation]);
    let resumed_model = Model::new(store.clone(), [Reply::Complete(Vec::new())]);
    let resumed = block_on(WorkerSession::claim(
        runtime(resumed_model.clone(), effect.clone(), scheduler),
        store,
        final_request,
    ))
    .unwrap();
    let mut task = block_on(resumed.run()).unwrap();
    assert!(matches!(poll(&mut task), Poll::Ready(Ok(Settlement::Completed))));
    assert_eq!(
        effect.calls.load(Ordering::SeqCst),
        2,
        "callback text cannot execute a tool"
    );

    let requests = resumed_model.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let messages = &requests[0].messages;
    let transcript = format!("{messages:?}");
    assert_eq!(transcript.matches("external-observation-data:").count(), 1);
    assert!(transcript.contains("unrelated tool completed"));
    assert!(transcript.contains("user remains in control"));
    assert!(!transcript.contains("display-only-progress"));
    assert!(!transcript.contains("may have executed"));
    let mut calls = std::collections::BTreeMap::new();
    let mut results = std::collections::BTreeMap::new();
    for message in messages {
        match message {
            Message::Assistant { tool_calls, .. } => {
                for call in tool_calls {
                    *calls.entry(call.id.as_str()).or_insert(0) += 1;
                }
            }
            Message::ToolResult { tool_call_id, .. } => {
                *results.entry(tool_call_id.as_str()).or_insert(0) += 1;
            }
            Message::User { content, .. } => assert!(
                !content.contains("external-observation-data:"),
                "external data cannot impersonate user intent"
            ),
            Message::ContextNote { note } => assert!(
                !note.text.contains("external-observation-data:"),
                "external data cannot impersonate trusted runtime guidance"
            ),
            _ => {}
        }
    }
    assert_eq!(
        calls, results,
        "every actual model-originated call has exactly its own result"
    );
    assert_eq!(
        calls.values().copied().sum::<usize>(),
        2,
        "no synthetic model commands were inserted"
    );
}
