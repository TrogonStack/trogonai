use std::num::{NonZeroU32, NonZeroU64};

use trogon_decider::{EventEncode, EventType};
use trogon_decider_runtime::{
    AppendStreamRequest, CommandPrincipal, Event, EventId, Headers, PrincipalId, PrincipalKind, StreamAppend,
    StreamPosition, StreamWritePrecondition,
};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_team::tool_permission::{
    AgentId, AttachmentId, CallerId, ConsumeToolPermission, ConsumeToolPermissionParams, DecideToolPermission,
    DecideToolPermissionParams, ManagedSessionId, NativeSessionId, PersonId, RequestToolPermission,
    RequestToolPermissionParams, ToolCallId, ToolPermissionDecided, ToolPermissionDecision, ToolPermissionEvent,
    ToolPermissionPhase, ToolPermissionRequested, ToolPermissionScope, ToolPermissionStreamId, UnixMillis,
    WithdrawToolPermission,
};
use trogon_team_service::TeamServiceError;
use uuid::Uuid;

use super::SessionToolPermissions;
use super::actor::actor_headers;
use super::config::ToolPermissionStoreConfig;
use super::store::ToolPermissionJetStreamStore;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn stream(tenant: &str, tool_call: &str) -> TestResult<ToolPermissionStreamId> {
    Ok(ToolPermissionStreamId::try_from(ToolPermissionScope {
        tenant_id: tenant.into(),
        project_id: "shop".into(),
        team_id: "checkout".into(),
        agent_id: AgentId::new("remy")?,
        agent_revision: NonZeroU64::MIN,
        managed_session_id: ManagedSessionId::new("session-remy")?,
        caller_id: CallerId::new("caller-remy")?,
        native_session_id: NativeSessionId::new("native-remy")?,
        attachment_id: AttachmentId::new("attach-remy")?,
        reserved_turn: NonZeroU64::MIN,
        tool_call_id: ToolCallId::new(tool_call)?,
        operation_digest: [1; 32],
        arguments_digest: [2; 32],
    })?)
}

fn actor(kind: PrincipalKind, id: &str) -> TestResult<CommandPrincipal> {
    Ok(CommandPrincipal::new(kind, PrincipalId::new(id)?))
}

fn request(id: &ToolPermissionStreamId) -> RequestToolPermission {
    RequestToolPermission::new(RequestToolPermissionParams {
        stream: id.clone(),
        agent_id: id.scope().agent_id.clone(),
        now: UnixMillis::new(1),
        expires_at: UnixMillis::new(100),
    })
}

fn decide(id: &ToolPermissionStreamId, decision: ToolPermissionDecision) -> TestResult<DecideToolPermission> {
    Ok(DecideToolPermission::new(DecideToolPermissionParams {
        stream: id.clone(),
        expected_revision: NonZeroU64::MIN,
        person_id: PersonId::new("ada")?,
        authorized: true,
        decision,
        now: UnixMillis::new(10),
    }))
}

fn consume(id: &ToolPermissionStreamId) -> TestResult<ConsumeToolPermission> {
    Ok(ConsumeToolPermission::new(ConsumeToolPermissionParams {
        stream: id.clone(),
        expected_revision: NonZeroU64::MIN.saturating_add(1),
        agent_id: AgentId::new("remy")?,
        caller_id: CallerId::new("caller-remy")?,
        attachment_id: AttachmentId::new("attach-remy")?,
        now: UnixMillis::new(20),
    }))
}

#[tokio::test]
async fn roundtrip_request_decide_and_wrong_actors() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    let capacity = NonZeroU32::new(1024 * 1024).ok_or("capacity")?;
    let permissions = SessionToolPermissions::open(js.clone(), "demo", capacity).await?;
    let id = stream("demo", "tool-a")?;
    let agent = actor(PrincipalKind::Agent, "remy")?;
    let person = actor(PrincipalKind::Person, "ada")?;
    let caller = actor(PrincipalKind::Agent, "caller-remy")?;

    assert!(matches!(
        permissions.request(&request(&id), &caller).await,
        Err(TeamServiceError::Denied)
    ));
    assert!(matches!(
        permissions.request(&request(&id), &person).await,
        Err(TeamServiceError::Denied)
    ));
    let opened = permissions.request(&request(&id), &agent).await?;
    assert_eq!(opened.revision(), Some(1));
    assert_eq!(permissions.request(&request(&id), &agent).await?, opened);
    assert!(matches!(
        permissions.read(&stream("foreign", "tool-a")?).await,
        Err(TeamServiceError::Denied)
    ));
    assert!(matches!(
        permissions.read(&stream("demo", "tool-b")?).await?.phase(),
        ToolPermissionPhase::Missing
    ));

    let approve = decide(&id, ToolPermissionDecision::ApproveOnce)?;
    let deny = decide(&id, ToolPermissionDecision::Deny)?;
    assert!(matches!(
        permissions.decide(&approve, &agent).await,
        Err(TeamServiceError::Denied)
    ));
    let stranger = actor(PrincipalKind::Person, "eve")?;
    assert!(matches!(
        permissions.decide(&approve, &stranger).await,
        Err(TeamServiceError::Denied)
    ));
    let (first, second) = tokio::join!(
        permissions.decide(&approve, &person),
        permissions.decide(&deny, &person)
    );
    let (winner, receipt) = match (first, second) {
        (Ok(state), Err(TeamServiceError::Conflict)) => (&approve, state),
        (Err(TeamServiceError::Conflict), Ok(state)) => (&deny, state),
        _ => return Err("expected one durable decision winner and one conflict".into()),
    };
    assert_eq!(receipt.revision(), Some(2));
    assert_eq!(permissions.decide(winner, &person).await?, receipt);
    Ok(())
}

#[tokio::test]
async fn revival_preserves_decision_and_consume_race_has_one_winner() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    let capacity = NonZeroU32::new(1024 * 1024).ok_or("capacity")?;
    let permissions = SessionToolPermissions::open(js.clone(), "demo", capacity).await?;
    let id = stream("demo", "tool-consume")?;
    let agent = actor(PrincipalKind::Agent, "remy")?;
    let person = actor(PrincipalKind::Person, "ada")?;

    let opened = permissions.request(&request(&id), &agent).await?;
    assert_eq!(opened.revision(), Some(1));
    let approved = permissions
        .decide(&decide(&id, ToolPermissionDecision::ApproveOnce)?, &person)
        .await?;
    assert!(matches!(approved.phase(), ToolPermissionPhase::Approved { .. }));

    drop(permissions);
    let revived = SessionToolPermissions::open(js.clone(), "demo", capacity).await?;
    assert_eq!(revived.read(&id).await?, approved);
    assert_eq!(
        revived
            .decide(&decide(&id, ToolPermissionDecision::ApproveOnce)?, &person)
            .await?,
        approved
    );

    let consume_cmd = consume(&id)?;
    assert!(matches!(
        revived.consume(&consume_cmd, &person).await,
        Err(TeamServiceError::Denied)
    ));
    let (first, second) = tokio::join!(
        revived.consume(&consume_cmd, &agent),
        revived.consume(&consume_cmd, &agent)
    );
    let receipt = match (first, second) {
        (Ok(state), Err(TeamServiceError::Conflict)) | (Err(TeamServiceError::Conflict), Ok(state)) => state,
        _ => return Err("expected exactly one consume winner and one conflict".into()),
    };
    assert!(matches!(receipt.phase(), ToolPermissionPhase::Consumed { .. }));
    assert_eq!(receipt.revision(), Some(3));
    assert!(matches!(
        revived.consume(&consume_cmd, &agent).await,
        Err(TeamServiceError::Conflict)
    ));
    assert_eq!(revived.read(&id).await?, receipt);

    let withdraw = WithdrawToolPermission::new(
        id.clone(),
        NonZeroU64::MIN.saturating_add(2),
        AgentId::new("remy")?,
        CallerId::new("caller-remy")?,
        AttachmentId::new("attach-remy")?,
        UnixMillis::new(30),
    );
    assert!(matches!(
        revived.withdraw(&withdraw, &agent).await,
        Err(TeamServiceError::InvalidInput)
    ));
    Ok(())
}

async fn inject(
    store: &ToolPermissionJetStreamStore,
    stream: &ToolPermissionStreamId,
    tip: Option<StreamPosition>,
    event: ToolPermissionEvent,
    actor: &CommandPrincipal,
) -> TestResult<StreamPosition> {
    let headers = actor_headers(actor)?;
    let response = store
        .append_stream(AppendStreamRequest {
            stream_id: stream,
            stream_write_precondition: StreamWritePrecondition::from(tip),
            events: vec![Event {
                id: EventId::new(Uuid::now_v7()),
                r#type: event.event_type()?.to_owned(),
                content: event.encode()?,
                headers,
            }],
        })
        .await?;
    Ok(response.stream_position)
}

#[tokio::test]
async fn replay_rejects_wrong_agent_and_wrong_person_persisted_principals() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    let capacity = NonZeroU32::new(1024 * 1024).ok_or("capacity")?;
    let permissions = SessionToolPermissions::open(js.clone(), "demo", capacity).await?;
    let store =
        ToolPermissionJetStreamStore::open(js.clone(), &ToolPermissionStoreConfig::new("demo", capacity)?).await?;

    let wrong_agent_stream = stream("demo", "tool-wrong-agent")?;
    let forged_agent = actor(PrincipalKind::Agent, "intruder")?;
    inject(
        &store,
        &wrong_agent_stream,
        None,
        ToolPermissionEvent::Requested(ToolPermissionRequested {
            scope: wrong_agent_stream.scope().clone(),
            revision: 1,
            requested_at: UnixMillis::new(1),
            expires_at: UnixMillis::new(100),
        }),
        &forged_agent,
    )
    .await?;
    assert!(matches!(
        permissions.read(&wrong_agent_stream).await,
        Err(TeamServiceError::InvalidHistory)
    ));

    let wrong_person_stream = stream("demo", "tool-wrong-person")?;
    let agent = actor(PrincipalKind::Agent, "remy")?;
    let requested_at = inject(
        &store,
        &wrong_person_stream,
        None,
        ToolPermissionEvent::Requested(ToolPermissionRequested {
            scope: wrong_person_stream.scope().clone(),
            revision: 1,
            requested_at: UnixMillis::new(1),
            expires_at: UnixMillis::new(100),
        }),
        &agent,
    )
    .await?;
    let forged_person = actor(PrincipalKind::Person, "eve")?;
    inject(
        &store,
        &wrong_person_stream,
        Some(requested_at),
        ToolPermissionEvent::Decided(ToolPermissionDecided {
            scope: wrong_person_stream.scope().clone(),
            revision: 2,
            person_id: PersonId::new("ada")?,
            decision: ToolPermissionDecision::ApproveOnce,
            decided_at: UnixMillis::new(10),
        }),
        &forged_person,
    )
    .await?;
    assert!(matches!(
        permissions.read(&wrong_person_stream).await,
        Err(TeamServiceError::InvalidHistory)
    ));

    // Empty headers (no command-actor) are also invalid history.
    let missing_actor = stream("demo", "tool-missing-actor")?;
    let requested = ToolPermissionEvent::Requested(ToolPermissionRequested {
        scope: missing_actor.scope().clone(),
        revision: 1,
        requested_at: UnixMillis::new(1),
        expires_at: UnixMillis::new(100),
    });
    store
        .append_stream(AppendStreamRequest {
            stream_id: &missing_actor,
            stream_write_precondition: StreamWritePrecondition::NoStream,
            events: vec![Event {
                id: EventId::new(Uuid::now_v7()),
                r#type: requested.event_type()?.to_owned(),
                content: requested.encode()?,
                headers: Headers::empty(),
            }],
        })
        .await?;
    assert!(matches!(
        permissions.read(&missing_actor).await,
        Err(TeamServiceError::InvalidHistory)
    ));
    Ok(())
}

#[tokio::test]
async fn replacing_protected_history_invalidates_the_open_handle() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    let capacity = NonZeroU32::new(1024 * 1024).ok_or("capacity")?;
    let permissions = SessionToolPermissions::open(js.clone(), "demo", capacity).await?;
    let config = ToolPermissionStoreConfig::new("demo", capacity)?;
    let id = stream("demo", "replacement")?;
    assert_eq!(permissions.read(&id).await?.revision(), None);
    js.delete_stream(config.stream_name()).await?;
    js.create_stream(config.stream_config()).await?;
    assert!(matches!(
        permissions.read(&id).await,
        Err(TeamServiceError::Unavailable)
    ));
    Ok(())
}
