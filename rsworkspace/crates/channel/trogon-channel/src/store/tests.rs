use super::*;
use crate::agent_port::AgentSessionId;
use crate::conversation::AgentId;
use crate::conversation_key::ConversationKey;
use futures::StreamExt as _;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_std::UuidV7Generator;
use uuid::Uuid;

fn endpoint(peer: &str) -> Endpoint {
    Endpoint::new("telegram", "bot", peer).expect("endpoint")
}

fn principal(id: &str) -> PrincipalId {
    PrincipalId::new(id).expect("principal")
}

fn record(principal: &PrincipalId) -> ConversationRecord {
    ConversationRecord {
        principal: principal.clone(),
        agent_id: AgentId::new("default").expect("agent id"),
        current_session: None,
        created_at: 1,
        last_activity_at: 1,
    }
}

/// Conversation ids handed out in a known order, so a record a call was
/// supposed to take back can be looked for by name.
const QUEUED_IDS: [Uuid; 2] = [
    Uuid::from_u128(0x0195_0000_7000_8000_0000_0000_0000_0001),
    Uuid::from_u128(0x0195_0000_7000_8000_0000_0000_0000_0002),
];

#[derive(Default)]
struct QueuedIds {
    handed_out: std::cell::Cell<usize>,
}

impl NowV7 for QueuedIds {
    fn now_v7(&self) -> Uuid {
        let index = self.handed_out.get();
        self.handed_out.set(index + 1);
        QUEUED_IDS[index]
    }
}

fn created(binding: EndpointBinding) -> ConversationId {
    match binding {
        EndpointBinding::Created(id) => id,
        EndpointBinding::AlreadyBound(id, _) => panic!("expected a fresh conversation, the endpoint was bound to {id}"),
    }
}

/// A bridge restarts far more often than it first starts, so opening the
/// existing buckets is the common path, not the exceptional one.
#[tokio::test]
async fn ensure_creates_its_buckets_then_reopens_them() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;

    let store = ChannelStore::ensure(&js, "first").await.expect("first ensure");
    let endpoint = endpoint("111");
    let principal = principal("user-1");
    store
        .link_endpoint(
            &principal,
            &PrincipalRecord {
                display_name: Some("Ada".to_string()),
                ..PrincipalRecord::default()
            },
            &endpoint,
        )
        .await
        .expect("link endpoint");

    let reopened = ChannelStore::ensure(&js, "first").await.expect("second ensure");

    assert_eq!(
        reopened.principal_for(&endpoint).await.expect("principal lookup"),
        Some(principal),
        "the second ensure must reopen the buckets rather than replace them"
    );
}

/// Two replicas booting together both race the same four buckets, and neither
/// losing the race is a provisioning failure.
#[tokio::test]
async fn ensure_is_idempotent_under_concurrent_creation() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;

    let (first, second) = tokio::join!(ChannelStore::ensure(&js, "race"), ChannelStore::ensure(&js, "race"));

    first.expect("one concurrent ensure");
    second.expect("the other concurrent ensure");
}

/// The regression this guards: a get that failed without JetStream answering
/// says nothing about whether the bucket exists. Reading it as absence sends the
/// bridge on to `STREAM.CREATE`, which applies some divergent fields as an
/// in-place update, so a momentary read failure could reconfigure live storage.
/// An unreachable API prefix is the cheapest way to fail a get for a reason
/// other than absence.
#[tokio::test]
async fn an_unreadable_bucket_is_not_treated_as_a_missing_one() {
    let server = JetStreamTestServer::start().await;
    let unreachable = jetstream::with_prefix(server.client().await, "NOT.THE.API");

    // Matched rather than `expect_err`ed because a `ChannelStore` is not
    // `Debug`: it is four live KV handles.
    let Err(error) = ChannelStore::ensure(&unreachable, "unreachable").await else {
        panic!("ensure must fail when the buckets cannot be read");
    };

    assert!(
        matches!(error, ChannelStoreError::OpenBucket { .. }),
        "expected the read failure to surface, got {error:?}"
    );

    let js = server.jetstream().await;
    assert!(
        js.get_key_value("channel_principals_unreachable").await.is_err(),
        "no bucket should have been created off the back of a read failure"
    );
}

/// The whole point of the four buckets: a conversation survives a restart, and
/// its session pointer is replaceable in place.
#[tokio::test]
async fn a_conversation_round_trips_through_its_buckets() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let store = ChannelStore::ensure(&js, "roundtrip").await.expect("ensure");

    let endpoint = endpoint("222");
    let principal = principal("user-2");
    let mut record = record(&principal);
    let id = created(
        store
            .create_conversation(&key(&endpoint), &record, &UuidV7Generator)
            .await
            .expect("create conversation"),
    );

    record.current_session = Some(AgentSessionId::new("sess-1").expect("session id"));
    store.update_conversation(&id, &record).await.expect("update");

    let (found_id, found) = store
        .conversation_for(&key(&endpoint))
        .await
        .expect("conversation lookup")
        .expect("conversation is bound");

    assert_eq!(found_id, id);
    assert_eq!(
        found.current_session,
        Some(AgentSessionId::new("sess-1").expect("session id"))
    );
    assert_eq!(found.principal, principal);
}

/// A binding can outlive the conversation it points at (the record aged out,
/// or was deleted, while the binding survived), and that dangling state must
/// read as unbound rather than panic on a missing record.
#[tokio::test]
async fn a_binding_with_no_conversation_record_reads_as_unbound() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let store = ChannelStore::ensure(&js, "dangling").await.expect("ensure");

    let endpoint = endpoint("333");
    let id = ConversationId::from_string("gone").expect("conversation id");

    // No public API writes a binding without its conversation record, so the
    // dangling state is written straight to the private `bindings` bucket.
    store
        .bindings
        .put(endpoint.kv_key(), serde_json::to_vec(&id).expect("encode id").into())
        .await
        .expect("write dangling binding");

    assert!(
        store
            .conversation_for(&key(&endpoint))
            .await
            .expect("conversation lookup")
            .is_none(),
        "a dangling binding must not be reported as a bound conversation"
    );

    // Reading as unbound is what sends the next message here, so this is the
    // only path that can clear the dangling pointer. Refusing the claim because
    // the key is taken would leave the endpoint unable to ever route again.
    let record = record(&principal("user-3"));
    let fresh = created(
        store
            .create_conversation(&key(&endpoint), &record, &UuidV7Generator)
            .await
            .expect("re-point the dangling binding"),
    );

    let (bound_id, _) = store
        .conversation_for(&key(&endpoint))
        .await
        .expect("conversation lookup")
        .expect("the endpoint routes again");
    assert_eq!(
        bound_id, fresh,
        "the endpoint must point at the conversation it can reach"
    );
}

/// Two workers can each read an endpoint as unbound and both get here, and only
/// one of them can own it: whoever binds second must not overwrite the winner's
/// binding, because nothing else knows the id it would bury and the user's chat
/// would carry on against a conversation no message ever reaches again.
#[tokio::test]
async fn a_second_conversation_on_one_endpoint_yields_to_the_one_already_bound() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let store = ChannelStore::ensure(&js, "contested").await.expect("ensure");

    let ids = QueuedIds::default();
    let endpoint = endpoint("666");
    let winner = created(
        store
            .create_conversation(&key(&endpoint), &record(&principal("user-6")), &ids)
            .await
            .expect("first claim"),
    );

    // What the loser sees: it read the endpoint as unbound before the winner
    // wrote, so it arrives with a record of its own already built.
    let outcome = store
        .create_conversation(&key(&endpoint), &record(&principal("user-6-again")), &ids)
        .await
        .expect("losing the claim is not a failure");
    let loser = ConversationId::from_string(QUEUED_IDS[1].simple().to_string()).expect("conversation id");

    let EndpointBinding::AlreadyBound(bound_id, bound_record) = outcome else {
        panic!("the second claim must yield to the binding already there, got {outcome:?}");
    };
    assert_eq!(bound_id, winner, "the winner's conversation is the endpoint's");
    assert_eq!(
        bound_record.principal,
        principal("user-6"),
        "the caller must be handed the record it has to continue on"
    );

    let (still_bound, _) = store
        .conversation_for(&key(&endpoint))
        .await
        .expect("conversation lookup")
        .expect("the endpoint is still bound");
    assert_eq!(still_bound, winner, "the loser must not have moved the binding");

    assert!(
        store
            .conversations
            .get(loser.as_str())
            .await
            .expect("read the rolled back record")
            .is_none(),
        "the record the loser wrote must not survive as an unreachable one"
    );
}

/// Whoever loses the claim has already built a record of its own, and the
/// caller cannot be handed that one back: nothing routes to it, and it is gone
/// by the time this returns. Both ways out of a reservation therefore have to
/// yield the record the endpoint really feeds.
#[test]
fn a_binding_hands_back_the_record_the_endpoint_routes_to() {
    let endpoint = endpoint("777");
    let mine = record(&principal("user-7"));
    let winner = record(&principal("user-7-first"));
    let fresh = ConversationId::from_string("fresh").expect("conversation id");
    let bound = ConversationId::from_string("bound").expect("conversation id");

    let (claimed, kept) = EndpointBinding::Created(fresh.clone()).into_conversation(&key(&endpoint), mine.clone());
    assert_eq!(claimed, fresh);
    assert_eq!(
        kept.principal, mine.principal,
        "a won claim carries on with the record the caller built"
    );

    let (yielded, adopted) =
        EndpointBinding::AlreadyBound(bound.clone(), winner.clone()).into_conversation(&key(&endpoint), mine);
    assert_eq!(yielded, bound);
    assert_eq!(
        adopted.principal, winner.principal,
        "a lost claim carries on with the record already bound, not the one just rolled back"
    );
}

/// Losing the claim still leaves this call's own record behind, and taking it
/// back can fail just as the rollback of a failed bind can. The loser then has
/// to be told, because it is holding the winner's conversation while a record
/// nothing reaches stays in the bucket. Same forcing as
/// `a_rollback_that_also_fails_reports_the_record_it_could_not_remove`: a
/// conversations bucket that accepts one write per subject takes the record and
/// refuses the delete marker that would remove it.
#[tokio::test]
async fn a_lost_claim_whose_rollback_fails_reports_the_record_it_could_not_remove() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;

    js.create_stream(jetstream::stream::Config {
        name: "KV_channel_conversations_lost".to_string(),
        subjects: vec!["$KV.channel_conversations_lost.>".to_string()],
        max_messages_per_subject: 1,
        discard: jetstream::stream::DiscardPolicy::New,
        discard_new_per_subject: true,
        ..Default::default()
    })
    .await
    .expect("a conversations bucket that refuses a second write to one subject");

    let store = ChannelStore::ensure(&js, "lost").await.expect("ensure");

    let ids = QueuedIds::default();
    let endpoint = endpoint("777");
    let winner = created(
        store
            .create_conversation(&key(&endpoint), &record(&principal("user-7")), &ids)
            .await
            .expect("first claim"),
    );

    let Err(error) = store
        .create_conversation(&key(&endpoint), &record(&principal("user-7-again")), &ids)
        .await
    else {
        panic!("losing the claim without being able to roll back must not read as success");
    };

    let ChannelStoreError::OrphanedConversation { conversation, .. } = error else {
        panic!("expected the failed rollback to surface as an orphaned record, got {error:?}");
    };
    assert_eq!(
        conversation.as_str(),
        QUEUED_IDS[1].simple().to_string(),
        "the error must name the loser's own record, not the winner's"
    );
    assert!(
        store
            .conversations
            .get(conversation.as_str())
            .await
            .expect("read the record the rollback could not remove")
            .is_some(),
        "the error must name a record that really is still there to be swept"
    );

    let (still_bound, _) = store
        .conversation_for(&key(&endpoint))
        .await
        .expect("conversation lookup")
        .expect("the endpoint is still bound");
    assert_eq!(still_bound, winner, "the loser must not have moved the binding");
}

/// The exposure the write order creates: the record goes in first so no binding
/// is ever briefly visible pointing at nothing, which leaves a failed binding
/// able to strand a record instead. Each attempt mints a fresh id, so without
/// the rollback every redelivery of one message would leave one more
/// unreachable record behind.
#[tokio::test]
async fn a_failed_binding_takes_the_conversation_record_with_it() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let store = ChannelStore::ensure(&js, "rollback").await.expect("ensure");

    // Dropping the bucket fails the binding write and nothing else, which is
    // the only case the rollback is there for.
    js.delete_key_value("channel_bindings_rollback")
        .await
        .expect("drop the bindings bucket");

    let endpoint = endpoint("444");
    let Err(error) = store
        .create_conversation(&key(&endpoint), &record(&principal("user-4")), &UuidV7Generator)
        .await
    else {
        panic!("create must fail when the binding cannot be written");
    };

    let conversation = match error {
        ChannelStoreError::BindEndpoint { conversation, .. } => conversation,
        other => panic!("expected the binding failure to surface, got {other:?}"),
    };

    assert!(
        store
            .conversations
            .get(conversation.as_str())
            .await
            .expect("read the rolled back record")
            .is_none(),
        "a conversation nothing can reach must not survive the call that failed to bind it"
    );
}

/// The rollback that keeps a failed bind from stranding a record can itself
/// fail, and then the record really is unreachable, so the error has to carry
/// both causes and the key an operator needs to sweep. A conversations bucket
/// that accepts one write per subject and refuses the next forces that
/// deterministically: the record write is the one it accepts, and the rollback's
/// delete marker is a second write to the same subject.
#[tokio::test]
async fn a_rollback_that_also_fails_reports_the_record_it_could_not_remove() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;

    // Hand-built rather than left to `ensure_bucket`, whose own config would
    // accept the rollback. `get_key_value` asks only for a per-subject limit of
    // at least one, so this still opens as the store's conversations bucket.
    js.create_stream(jetstream::stream::Config {
        name: "KV_channel_conversations_orphan".to_string(),
        subjects: vec!["$KV.channel_conversations_orphan.>".to_string()],
        max_messages_per_subject: 1,
        discard: jetstream::stream::DiscardPolicy::New,
        discard_new_per_subject: true,
        ..Default::default()
    })
    .await
    .expect("a conversations bucket that refuses a second write to one subject");

    let store = ChannelStore::ensure(&js, "orphan").await.expect("ensure");

    js.delete_key_value("channel_bindings_orphan")
        .await
        .expect("drop the bindings bucket so only the bind fails");

    let Err(error) = store
        .create_conversation(&key(&endpoint("555")), &record(&principal("user-5")), &UuidV7Generator)
        .await
    else {
        panic!("create must fail when the binding cannot be written");
    };

    let ChannelStoreError::OrphanedConversation { conversation, .. } = error else {
        panic!("expected the failed rollback to surface as an orphaned record, got {error:?}");
    };

    assert!(
        store
            .conversations
            .get(conversation.as_str())
            .await
            .expect("read the record the rollback could not remove")
            .is_some(),
        "the error must name a record that really is still there to be swept"
    );
}

/// Re-pointing a binding whose record is gone is a compare-and-swap, so it can
/// be refused, and then this call has written a record it never bound: the same
/// strand the failed claim leaves, reached the other way. A bindings bucket that
/// accepts one write per subject forces it deterministically: the dangling
/// binding is the write it accepts, and the swap that would replace it is a
/// second write to the same subject.
#[tokio::test]
async fn a_refused_re_point_takes_the_conversation_record_with_it() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;

    js.create_stream(jetstream::stream::Config {
        name: "KV_channel_bindings_repoint".to_string(),
        subjects: vec!["$KV.channel_bindings_repoint.>".to_string()],
        max_messages_per_subject: 1,
        discard: jetstream::stream::DiscardPolicy::New,
        discard_new_per_subject: true,
        ..Default::default()
    })
    .await
    .expect("a bindings bucket that refuses a second write to one subject");

    let store = ChannelStore::ensure(&js, "repoint").await.expect("ensure");

    let endpoint = endpoint("888");
    let gone = ConversationId::from_string("gone").expect("conversation id");
    store
        .bindings
        .put(endpoint.kv_key(), serde_json::to_vec(&gone).expect("encode id").into())
        .await
        .expect("write dangling binding");

    let Err(error) = store
        .create_conversation(&key(&endpoint), &record(&principal("user-8")), &UuidV7Generator)
        .await
    else {
        panic!("create must fail when the dangling binding cannot be replaced");
    };

    let ChannelStoreError::BindEndpoint {
        conversation,
        source: ReserveEndpointError::Repoint(_),
        ..
    } = error
    else {
        panic!("expected the refused swap to surface as a bind failure, got {error:?}");
    };

    assert!(
        store
            .conversations
            .get(conversation.as_str())
            .await
            .expect("read the rolled back record")
            .is_none(),
        "a conversation nothing can reach must not survive the call that failed to bind it"
    );

    let still_dangling: ConversationId = serde_json::from_slice(
        &store
            .bindings
            .get(endpoint.kv_key())
            .await
            .expect("read the binding")
            .expect("the binding is still there"),
    )
    .expect("decode the binding");
    assert_eq!(
        still_dangling, gone,
        "a refused swap must leave the binding as it found it"
    );
}

/// A lost claim is read back before it is yielded to, and that read can fail
/// just as the writes around it can. The record this call wrote is unreachable
/// either way, so it has to come back out: a binding holding bytes that are not
/// a conversation id fails the read deterministically, where a KV outage would
/// only fail it sometimes.
#[tokio::test]
async fn a_claim_that_cannot_be_read_back_takes_the_conversation_record_with_it() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let store = ChannelStore::ensure(&js, "unreadable").await.expect("ensure");

    let endpoint = endpoint("999");
    store
        .bindings
        .put(endpoint.kv_key(), "not a conversation id".into())
        .await
        .expect("write a binding nothing can decode");

    let Err(error) = store
        .create_conversation(&key(&endpoint), &record(&principal("user-9")), &UuidV7Generator)
        .await
    else {
        panic!("create must fail when the claim it lost cannot be read");
    };

    let ChannelStoreError::BindEndpoint {
        conversation,
        source: ReserveEndpointError::Follow(BoundConversationError::Decode(_)),
        ..
    } = error
    else {
        panic!("expected the unreadable claim to surface as a bind failure, got {error:?}");
    };

    assert!(
        store
            .conversations
            .get(conversation.as_str())
            .await
            .expect("read the rolled back record")
            .is_none(),
        "a conversation nothing can reach must not survive the read that failed to follow its claim"
    );
}

/// `ensure_is_idempotent_under_concurrent_creation` races two *identical*
/// configs, and neither side ever takes this arm: `STREAM.CREATE` only
/// errors when the stream that beat it has a different config, and an
/// identical race succeeds silently on both sides. Reaching the arm needs a
/// differently-configured bucket to exist by the time the create runs, and
/// which of two concurrent calls the scheduler and the server put first is
/// not something a test gets to decide, so the halves of `ensure_bucket` are
/// called in the order the losing interleaving would have produced.
#[tokio::test]
async fn a_bucket_created_with_a_different_config_between_the_get_and_the_create_is_still_opened() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let bucket = "conflict".to_string();

    // Matched rather than `expect_err`ed because a `Store` is not `Debug`.
    let Err(missing) = js.get_key_value(&bucket).await else {
        panic!("the bucket must be absent for the create half to be what runs next");
    };
    assert!(
        is_get_key_value_not_found(&missing),
        "expected the bucket to read as absent, got {missing:?}"
    );

    js.create_key_value(jetstream::kv::Config {
        bucket: bucket.clone(),
        history: 1,
        storage: jetstream::stream::StorageType::File,
        ..Default::default()
    })
    .await
    .expect("the other replica's create must land for there to be anything to recover");

    create_bucket(&js, registry_bucket(bucket.clone()))
        .await
        .expect("create_bucket must open the bucket the replica that beat it left behind");

    let mut stream = js
        .get_stream(format!("KV_{bucket}"))
        .await
        .expect("the bucket the other replica created must still be there");
    let info = stream.info().await.expect("stream info");
    assert_eq!(
        info.config.max_messages_per_subject, 1,
        "the surviving config must be the winner's, not the rejected create's"
    );
}

/// `STREAM.CREATE` also rejects a bucket for reasons that have nothing to do
/// with a name already in use, and that class of failure must surface as-is
/// rather than being mistaken for the recoverable race above. A stream that
/// already claims this bucket's subject space under a different name forces
/// exactly that: JetStream reports a subject overlap (error code 10065), not
/// the name-in-use conflict (10058) `is_create_key_value_already_exists`
/// looks for, and the claim sits there deterministically before
/// `ensure_bucket` ever runs, so there is no race to lose.
#[tokio::test]
async fn a_bucket_whose_subject_space_is_already_claimed_fails_to_create() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let bucket = "claimed".to_string();

    js.create_stream(jetstream::stream::Config {
        name: "squatter".to_string(),
        subjects: vec![format!("$KV.{bucket}.>")],
        ..Default::default()
    })
    .await
    .expect("claim the bucket's subject space under an unrelated stream name");

    let Err(error) = ensure_bucket(&js, registry_bucket(bucket)).await else {
        panic!("ensure_bucket must fail when STREAM.CREATE is rejected for a reason other than a name conflict");
    };

    assert!(
        matches!(error, ChannelStoreError::CreateBucket { .. }),
        "expected the create failure to surface as-is, got {error:?}"
    );
}

/// `create_bucket`'s already-exists arm recovers by reading the bucket back,
/// and that read can itself fail. A stream claiming the bucket's name with
/// `max_messages_per_subject` below the minimum a real KV config ever
/// produces (`kv_to_stream_config` floors it at 1) forces exactly that: the
/// name conflict sends the create off to recover, and the recovery read
/// rejects what it finds as not a valid KV store rather than returning it.
#[tokio::test]
async fn a_recovery_read_that_also_fails_surfaces_as_a_bucket_read_failure() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let bucket = "conflict-broken".to_string();

    // Plain `create_stream`, not `create_key_value`, because the KV wrapper
    // floors `max_messages_per_subject` at 1 and could never produce this.
    js.create_stream(jetstream::stream::Config {
        name: format!("KV_{bucket}"),
        subjects: vec![format!("$KV.{bucket}.>")],
        max_messages_per_subject: 0,
        ..Default::default()
    })
    .await
    .expect("the conflicting bucket must exist for there to be a recovery read to fail");

    let Err(error) = create_bucket(&js, registry_bucket(bucket.clone())).await else {
        panic!("create_bucket must fail when its own recovery read also fails");
    };
    assert!(
        matches!(error, ChannelStoreError::OpenBucket { .. }),
        "expected the recovery read failure to surface, got {error:?}"
    );
}

/// A plain lookup carries the same two failures a reservation does, and it has
/// no reservation to unwind, so they have to arrive as themselves rather than
/// wrapped in a bind failure. A binding that is not a conversation id fails the
/// decode; a conversations bucket that is gone fails the read.
#[tokio::test]
async fn a_lookup_reports_a_binding_it_cannot_decode_and_a_record_it_cannot_read() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let store = ChannelStore::ensure(&js, "unfollowable").await.expect("ensure");

    let undecodable = endpoint("777");
    store
        .bindings
        .put(undecodable.kv_key(), "not a conversation id".into())
        .await
        .expect("write a binding nothing can decode");

    let Err(error) = store.conversation_for(&key(&undecodable)).await else {
        panic!("a lookup must fail when the binding it finds is not a conversation id");
    };
    assert!(
        matches!(error, ChannelStoreError::Decode(_)),
        "expected the decode failure to surface as itself, got {error:?}"
    );

    let unreadable = endpoint("888");
    let record = record(&principal("user-8"));
    let bound = created(
        store
            .create_conversation(&key(&unreadable), &record, &UuidV7Generator)
            .await
            .expect("bind an endpoint to a record that can still be read"),
    );

    // The binding survives its conversation here, which no public API does: the
    // record is not deleted, the bucket holding it is, so the read fails for a
    // reason other than absence.
    js.delete_key_value("channel_conversations_unfollowable")
        .await
        .expect("take the conversations bucket out from under the binding");

    let Err(error) = store.conversation_for(&key(&unreadable)).await else {
        panic!("a lookup must fail when the record its binding leads to cannot be read: {bound}");
    };
    assert!(
        matches!(error, ChannelStoreError::Read(_)),
        "expected the read failure to surface as itself, got {error:?}"
    );
}

/// A message is unhandled until marked, and the mark is scoped to the endpoint
/// it arrived on: platforms number messages per chat, so one chat's message 7
/// says nothing about another's.
#[tokio::test]
async fn a_handled_message_is_remembered_for_its_endpoint_only() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let store = ChannelStore::ensure(&js, "handled").await.expect("ensure");
    let message = MessageRef::from(7);
    let (here, elsewhere) = (endpoint("111"), endpoint("222"));

    assert!(!store.is_handled(&here, &message).await.expect("lookup"));
    store.mark_handled(&here, &message).await.expect("mark");
    store
        .mark_handled(&here, &message)
        .await
        .expect("marking twice is harmless");

    assert!(store.is_handled(&here, &message).await.expect("lookup"));
    assert!(!store.is_handled(&elsewhere, &message).await.expect("lookup"));
    assert!(!store.is_handled(&here, &MessageRef::from(8)).await.expect("lookup"));
}

/// A message reference is opaque and need not be a KV key (an email
/// `Message-ID` carries `<`, `@` and `>`), yet it still has to be recordable.
#[tokio::test]
async fn a_message_reference_that_is_not_a_kv_key_is_still_recorded() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let store = ChannelStore::ensure(&js, "opaque").await.expect("ensure");
    let message = MessageRef::new("<abc.123@mail.example>").expect("message ref");

    store.mark_handled(&endpoint("111"), &message).await.expect("mark");
    assert!(store.is_handled(&endpoint("111"), &message).await.expect("lookup"));
}

/// The marker bucket expires entries on its own; without a max age it would
/// grow by one key per message forever.
#[tokio::test]
async fn the_handled_bucket_forgets_on_its_own() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    ChannelStore::ensure(&js, "ttl").await.expect("ensure");

    let mut stream = js.get_stream("KV_channel_handled_ttl").await.expect("handled bucket");
    let info = stream.info().await.expect("stream info");
    assert_eq!(info.config.max_age, HANDLED_RETENTION);
    assert_eq!(info.config.max_messages_per_subject, 1);
}

/// The binding key for a chat with no threads, which is the endpoint's own.
fn key(endpoint: &Endpoint) -> ConversationKey {
    ConversationKey::chat(endpoint)
}

/// Each thread of one chat is a conversation of its own, and the chat without
/// a thread keeps the binding it always had, so nothing already stored moves.
#[tokio::test]
async fn each_thread_of_a_chat_binds_its_own_conversation() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let store = ChannelStore::ensure(&js, "threads").await.expect("store");
    let endpoint = Endpoint::new("slack", "mybot", "C0CHAN").expect("endpoint");
    let thread = |id: &str| ConversationKey::new(endpoint.clone(), Some(crate::ThreadRef::new(id).expect("thread")));

    let mut bound = Vec::new();
    for key in [key(&endpoint), thread("1"), thread("2")] {
        let (id, _) = store
            .create_conversation(&key, &record(&principal("user-t")), &UuidV7Generator)
            .await
            .expect("bound")
            .into_conversation(&key, record(&principal("user-t")));
        assert_eq!(
            store
                .conversation_for(&key)
                .await
                .expect("lookup")
                .map(|(found, _)| found),
            Some(id.clone())
        );
        bound.push(id);
    }
    bound.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    bound.dedup();
    assert_eq!(bound.len(), 3, "the chat and each thread are three conversations");

    let legacy = js.get_key_value("channel_bindings_threads").await.expect("bucket");
    assert!(
        legacy.get(endpoint.kv_key()).await.expect("get").is_some(),
        "the threadless conversation sits at the endpoint's own key"
    );
}

/// A thread found idle but rebound before the sweep reaches it came back to
/// life, and is left with its binding and record.
#[tokio::test]
async fn a_thread_that_changed_after_it_was_found_idle_is_not_forgotten() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let store = ChannelStore::ensure(&js, "revived").await.expect("store");
    let channel = Endpoint::new("slack", "mybot", "C0CHAN").expect("endpoint");
    let thread = ConversationKey::new(channel, Some(crate::ThreadRef::from(1)));
    let mut old = record(&principal("user-r"));
    old.last_activity_at = 0;
    store
        .create_conversation(&thread, &old, &UuidV7Generator)
        .await
        .expect("bound");

    let idle = store.idle_threads(100).await.expect("listed");
    assert_eq!(idle.len(), 1);
    // A turn reaches the thread before the sweep does.
    let (id, mut current) = store.conversation_for(&thread).await.expect("lookup").expect("bound");
    assert_eq!(
        store.mark_active(&id, &mut current, 500).await.expect("marked"),
        crate::Activity::Marked
    );

    assert_eq!(
        store.forget_thread(&idle[0]).await.expect("settled"),
        crate::ForgetOutcome::Revived
    );
    assert!(store.conversation_for(&thread).await.expect("lookup").is_some());
}

/// A sweep that reaches a thread first wins: a turn that read the record
/// before it was forgotten finds it gone when it marks it active, rather than
/// writing back a record no binding leads to.
#[tokio::test]
async fn a_turn_that_reaches_a_thread_after_it_was_forgotten_finds_it_gone() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let store = ChannelStore::ensure(&js, "racing").await.expect("store");
    let channel = Endpoint::new("slack", "mybot", "C0CHAN").expect("endpoint");
    let thread = ConversationKey::new(channel, Some(crate::ThreadRef::from(1)));
    let mut old = record(&principal("user-s"));
    old.last_activity_at = 0;
    store
        .create_conversation(&thread, &old, &UuidV7Generator)
        .await
        .expect("bound");
    let (id, mut read_by_the_turn) = store.conversation_for(&thread).await.expect("lookup").expect("bound");

    let idle = store.idle_threads(100).await.expect("listed");
    assert_eq!(
        store.forget_thread(&idle[0]).await.expect("settled"),
        crate::ForgetOutcome::Forgotten
    );

    assert_eq!(
        store
            .mark_active(&id, &mut read_by_the_turn, 500)
            .await
            .expect("checked"),
        crate::Activity::Gone
    );
    assert!(
        store.conversation_for(&thread).await.expect("lookup").is_none(),
        "nothing written back"
    );
}

/// A room is linked in its own name, with who opened it on its record, and of
/// two adoptions racing for it the first wins: the second is told who owns it.
#[tokio::test]
async fn a_room_is_adopted_in_its_own_name_and_racing_adoptions_settle_on_the_first() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let store = ChannelStore::ensure(&js, "adopt").await.expect("store");
    let room = endpoint("-100");
    let own = PrincipalId::room(&room);

    assert_eq!(
        store.adopt_room(&principal("alice"), &room).await.expect("adopted"),
        Adopted::Opened(own.clone())
    );
    assert_eq!(
        store.adopt_room(&principal("bob"), &room).await.expect("settled"),
        Adopted::AlreadyOwned(own.clone())
    );
    assert_eq!(store.principal_for(&room).await.expect("lookup"), Some(own.clone()));

    assert_eq!(
        adopted_by(&js, "adopt", &room).await,
        Some(principal("alice")),
        "who opened the room is kept"
    );
    let principals = js.get_key_value("channel_principals_adopt").await.expect("bucket");
    assert!(
        principals.get("alice").await.expect("get").is_none(),
        "the adopter's own record is untouched"
    );
}

/// Who the room's principal record says opened it.
async fn adopted_by(js: &jetstream::Context, prefix: &str, room: &Endpoint) -> Option<PrincipalId> {
    let principals = js
        .get_key_value(format!("channel_principals_{prefix}"))
        .await
        .expect("bucket");
    let record = principals
        .get(PrincipalId::room(room).as_str())
        .await
        .expect("get")
        .expect("recorded");
    serde_json::from_slice::<PrincipalRecord>(&record)
        .expect("decode")
        .adopted_by
}

/// An adoption whose record could not be written leaves the room unlinked, so
/// the message's retry adopts it afresh, record and all.
#[tokio::test]
async fn an_adoption_that_could_not_be_recorded_is_completed_by_a_retry() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let store = ChannelStore::ensure(&js, "unrecorded").await.expect("store");
    let room = endpoint("-100");

    js.delete_key_value("channel_principals_unrecorded")
        .await
        .expect("drop the principals bucket so only the record fails");
    store
        .adopt_room(&principal("alice"), &room)
        .await
        .expect_err("no record");
    assert_eq!(
        store.principal_for(&room).await.expect("lookup"),
        None,
        "the room is not open without a record of who opened it"
    );

    let store = ChannelStore::ensure(&js, "unrecorded").await.expect("store");
    assert_eq!(
        store.adopt_room(&principal("alice"), &room).await.expect("adopted"),
        Adopted::Opened(PrincipalId::room(&room))
    );
    assert_eq!(adopted_by(&js, "unrecorded", &room).await, Some(principal("alice")));
}

/// Deleting a room's link closes it, and the next linked sender to speak opens
/// it again, under their own name rather than whoever opened it before.
#[tokio::test]
async fn a_room_whose_link_was_deleted_is_adopted_again() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let store = ChannelStore::ensure(&js, "reopen").await.expect("store");
    let endpoints = js.get_key_value("channel_endpoints_reopen").await.expect("bucket");
    let room = endpoint("-100");
    let opened = Adopted::Opened(PrincipalId::room(&room));

    assert_eq!(
        store.adopt_room(&principal("alice"), &room).await.expect("adopted"),
        opened
    );
    endpoints.delete(room.kv_key()).await.expect("deleted");
    assert_eq!(store.principal_for(&room).await.expect("lookup"), None);
    assert_eq!(
        store.adopt_room(&principal("bob"), &room).await.expect("reopened"),
        opened
    );
    assert_eq!(adopted_by(&js, "reopen", &room).await, Some(principal("bob")));

    endpoints.purge(room.kv_key()).await.expect("purged");
    assert_eq!(
        store.adopt_room(&principal("carol"), &room).await.expect("reopened"),
        opened
    );
    assert_eq!(adopted_by(&js, "reopen", &room).await, Some(principal("carol")));
}

/// An adoption that loses the room cannot leave its own sender named, whichever
/// side of the winning claim its record lands on.
#[tokio::test]
async fn an_adoption_that_lost_does_not_rename_the_winners_room() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let store = ChannelStore::ensure(&js, "lost").await.expect("store");
    let (alice, bob) = (principal("alice"), principal("bob"));
    let before = endpoint("-100");
    let own = PrincipalId::room(&before);

    store.record_adoption(&bob, &before, 0).await.expect("recorded first");
    assert_eq!(
        store.claim_room(&alice, &before).await.expect("claimed"),
        Adopted::Opened(own.clone())
    );
    assert_eq!(
        store.claim_room(&bob, &before).await.expect("settled"),
        Adopted::AlreadyOwned(own)
    );
    assert_eq!(adopted_by(&js, "lost", &before).await.as_ref(), Some(&alice));

    let after = endpoint("-200");
    store.adopt_room(&alice, &after).await.expect("adopted");
    store.record_adoption(&bob, &after, 0).await.expect("yielded");
    assert_eq!(adopted_by(&js, "lost", &after).await.as_ref(), Some(&alice));
}

/// Of many adoptions racing for a room exactly one opens it, and the record
/// names that one's sender however the writes interleaved, whether the room is
/// new or was closed before.
#[tokio::test]
async fn racing_adoptions_leave_the_winners_name_on_the_room() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let store = ChannelStore::ensure(&js, "race").await.expect("store");
    let endpoints = js.get_key_value("channel_endpoints_race").await.expect("bucket");
    let room = endpoint("-100");
    let adopters: Vec<PrincipalId> = (0..8).map(|n| principal(&format!("member-{n}"))).collect();

    for _ in 0..20 {
        let adopted = futures::future::join_all(adopters.iter().map(|adopter| store.adopt_room(adopter, &room))).await;
        let openers: Vec<&PrincipalId> = adopters
            .iter()
            .zip(adopted)
            .filter(|(_, adopted)| matches!(adopted.as_ref().expect("settled"), Adopted::Opened(_)))
            .map(|(adopter, _)| adopter)
            .collect();
        assert_eq!(openers.len(), 1, "one adoption wins, got {openers:?}");
        assert_eq!(adopted_by(&js, "race", &room).await.as_ref(), Some(openers[0]));
        endpoints.delete(room.kv_key()).await.expect("closed");
    }
}

fn ready(object: &str) -> crate::MediaRecord {
    crate::MediaRecord::Ready {
        object_ref: object.to_string(),
        mime: crate::event::MimeType::new("image/jpeg").expect("mime"),
        size: 10,
    }
}

/// A reader waiting on an attachment sees an outcome recorded before it began
/// at once, and one recorded while it waits as it lands.
#[tokio::test]
async fn a_reader_sees_an_attachments_outcome_whenever_it_is_recorded() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let store = ChannelStore::ensure(&js, "media").await.expect("store");
    let chat = endpoint("42");
    let early = crate::PlatformRef::new("early").expect("ref");
    let late = crate::PlatformRef::new("late").expect("ref");

    store
        .record_media(&chat, &early, &ready("o-early"))
        .await
        .expect("recorded");
    assert!(matches!(
        store.await_media(&chat, &early, std::time::Duration::from_secs(5)).await.expect("waited"),
        crate::MediaOutcome::Recorded(crate::MediaRecord::Ready { object_ref, .. }) if object_ref == "o-early"
    ));

    let (outcome, ()) = tokio::join!(
        store.await_media(&chat, &late, std::time::Duration::from_secs(5)),
        async {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            store
                .record_media(
                    &chat,
                    &late,
                    &crate::MediaRecord::Failed {
                        error: "too large".to_string(),
                    },
                )
                .await
                .expect("recorded");
        }
    );
    assert_eq!(
        outcome.expect("waited"),
        crate::MediaOutcome::Recorded(crate::MediaRecord::Failed {
            error: "too large".to_string()
        })
    );
}

/// Nothing recorded by the deadline is unavailable, decided by the deadline
/// alone; and one account's record never answers for another's handle.
#[tokio::test]
async fn an_unrecorded_attachment_is_unavailable_and_accounts_do_not_share_records() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let store = ChannelStore::ensure(&js, "media2").await.expect("store");
    let handle = crate::PlatformRef::new("shared-handle").expect("ref");
    let ours = Endpoint::new("telegram", "bot", "42").expect("endpoint");
    let theirs = Endpoint::new("telegram", "otherbot", "42").expect("endpoint");

    store
        .record_media(&theirs, &handle, &ready("theirs"))
        .await
        .expect("recorded");
    assert_eq!(
        store
            .await_media(&ours, &handle, std::time::Duration::from_millis(300))
            .await
            .expect("waited"),
        crate::MediaOutcome::Unavailable
    );
    assert!(!store.media_recorded(&ours, &handle).await.expect("checked"));
    assert!(store.media_recorded(&theirs, &handle).await.expect("checked"));
}

/// A watch that ends, fails to open or breaks off is replaced: the outcome is
/// still seen when it lands, and only the deadline says there is none.
#[tokio::test]
async fn a_broken_watch_is_replaced_until_the_outcome_lands() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let store = ChannelStore::ensure(&js, "media3").await.expect("store");
    let chat = endpoint("42");
    let handle = crate::PlatformRef::new("doc").expect("ref");
    store
        .record_media(&chat, &handle, &ready("o-doc"))
        .await
        .expect("recorded");

    let key = handle.kv_key(&chat);
    let opened = std::cell::Cell::new(0);
    let value = first_put(async || {
        opened.set(opened.get() + 1);
        match opened.get() {
            1 => Ok(futures::stream::empty().boxed()),
            2 => Err(jetstream::kv::WatchError::new(jetstream::kv::WatchErrorKind::TimedOut)),
            3 => {
                let broken = jetstream::kv::WatcherError::new(jetstream::kv::WatcherErrorKind::Other);
                Ok(futures::stream::iter([Err(broken)]).boxed())
            }
            _ => store.media.watch_with_history(&key).await.map(|watch| watch.boxed()),
        }
    })
    .await;

    assert_eq!(opened.get(), 4);
    assert_eq!(
        serde_json::from_slice::<crate::MediaRecord>(&value).expect("record"),
        ready("o-doc")
    );
}

/// A failure never replaces an outcome: an attempt that gave up has nothing to
/// say about a file another attempt stored. A stored file replaces a failure.
#[tokio::test]
async fn a_failure_is_recorded_only_where_nothing_is() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let store = ChannelStore::ensure(&js, "media4").await.expect("store");
    let chat = endpoint("42");
    let failed = crate::MediaRecord::Failed {
        error: "gave up".to_string(),
    };
    let outcome = async |handle: &crate::PlatformRef| {
        store
            .await_media(&chat, handle, std::time::Duration::from_secs(1))
            .await
            .expect("waited")
    };

    let stored = crate::PlatformRef::new("stored").expect("ref");
    for (record, expected) in [
        (ready("o-1"), MediaWrite::Written),
        (failed.clone(), MediaWrite::AlreadyRecorded),
    ] {
        assert_eq!(
            store.record_media(&chat, &stored, &record).await.expect("recorded"),
            expected
        );
    }
    assert_eq!(outcome(&stored).await, crate::MediaOutcome::Recorded(ready("o-1")));

    let recovered = crate::PlatformRef::new("recovered").expect("ref");
    for record in [failed, ready("o-2")] {
        assert_eq!(
            store.record_media(&chat, &recovered, &record).await.expect("recorded"),
            MediaWrite::Written
        );
    }
    assert_eq!(outcome(&recovered).await, crate::MediaOutcome::Recorded(ready("o-2")));
}
