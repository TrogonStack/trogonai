use super::sweep;
use crate::BufferedRenderClient;
use crate::thread_idle_ttl::ThreadIdleTtl;
use std::cell::RefCell;
use trogon_channel::{
    AgentId, AgentPort, AgentSessionId, ChannelStore, ConversationKey, ConversationRecord, Endpoint, InboundEvent,
    PrincipalId, PromptOutcome, ReleaseReason, ReleaseStep, SessionRelease, ThreadRef,
};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_std::UuidV7Generator;

#[derive(Debug, thiserror::Error)]
#[error("unused")]
struct UnusedError;

impl trogon_channel::AgentPortError for UnusedError {
    fn is_session_lost(&self) -> bool {
        false
    }
}

/// An agent that only records what it is asked to release.
#[derive(Default)]
struct Releases(RefCell<Vec<(String, ReleaseReason)>>);

impl AgentPort for Releases {
    type Error = UnusedError;

    async fn create_session(&self, _: &ConversationRecord) -> Result<AgentSessionId, Self::Error> {
        Err(UnusedError)
    }

    async fn prompt(&self, _: &AgentSessionId, _: &InboundEvent) -> Result<PromptOutcome, Self::Error> {
        Err(UnusedError)
    }

    async fn cancel(&self, _: &AgentSessionId) -> Result<(), Self::Error> {
        Ok(())
    }

    async fn release_session(&self, session: &AgentSessionId, reason: ReleaseReason) -> SessionRelease {
        self.0.borrow_mut().push((session.as_str().to_string(), reason));
        SessionRelease {
            cancelled: ReleaseStep::Done,
            closed: ReleaseStep::Done,
        }
    }
}

const NOW: i64 = 10_000_000;

async fn conversation(store: &ChannelStore, key: &ConversationKey, session: Option<&str>, last_active: i64) {
    let record = ConversationRecord {
        principal: PrincipalId::new("user-1").expect("principal"),
        agent_id: AgentId::new("default").expect("agent"),
        current_session: session.map(|session| AgentSessionId::new(session).expect("session")),
        created_at: last_active,
        last_activity_at: last_active,
    };
    store
        .create_conversation(key, &record, &UuidV7Generator)
        .await
        .expect("bound");
}

/// A thread quiet past the TTL is forgotten and its session released; a
/// thread still in use, and a chat's own conversation however old, are kept.
#[tokio::test]
async fn a_sweep_forgets_threads_quiet_past_the_ttl_and_keeps_everything_else() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let store = ChannelStore::ensure(&js, "idle").await.expect("store");
    let channel = Endpoint::new("slack", "mybot", "C0CHAN").expect("endpoint");
    let thread = |id: u64| ConversationKey::new(channel.clone(), Some(ThreadRef::from(id)));
    let ttl = "1".parse::<ThreadIdleTtl>().expect("an hour");
    let stale = NOW - 2 * 3600;

    conversation(&store, &thread(1), Some("sess-stale"), stale).await;
    conversation(&store, &thread(2), Some("sess-fresh"), NOW - 60).await;
    conversation(&store, &ConversationKey::chat(&channel), Some("sess-chat"), stale).await;

    let port = Releases::default();
    let renderer = BufferedRenderClient::new();
    assert_eq!(sweep(&store, &port, &renderer, ttl, NOW).await, 1);

    assert_eq!(*port.0.borrow(), [("sess-stale".to_string(), ReleaseReason::Idle)]);
    assert!(
        store.conversation_for(&thread(1)).await.expect("lookup").is_none(),
        "forgotten"
    );
    assert!(
        store.conversation_for(&thread(2)).await.expect("lookup").is_some(),
        "still in use"
    );
    assert!(
        store
            .conversation_for(&ConversationKey::chat(&channel))
            .await
            .expect("lookup")
            .is_some(),
        "a chat's own conversation is never swept"
    );

    assert_eq!(
        sweep(&store, &port, &renderer, ttl, NOW).await,
        0,
        "nothing left to forget"
    );
    assert_eq!(port.0.borrow().len(), 1);
}
