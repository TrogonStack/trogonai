use std::num::{NonZeroU32, NonZeroU64};

use trogon_decider_runtime::{CommandPrincipal, PrincipalId, PrincipalKind};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_team::input::{
    AgentId, AnswerSessionInput, AnswerSessionInputParams, AttachmentId, CallerId, InputScope, InputStreamId,
    ManagedSessionId, PeerMessageId, PersonId, RequestId, RequestSessionInput, RequestSessionInputParams,
    SessionInputDecision, UnixMillis,
};
use trogon_team_service::TeamServiceError;

use super::SessionInputs;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn stream(tenant: &str, pin: &str) -> TestResult<InputStreamId> {
    Ok(InputStreamId::try_from(InputScope {
        tenant_id: tenant.into(),
        project_id: "shop".into(),
        team_id: "checkout".into(),
        agent_id: AgentId::new("remy")?,
        caller_id: CallerId::new("caller-remy")?,
        managed_session_id: ManagedSessionId::new("session-remy")?,
        attachment_id: AttachmentId::new(pin)?,
        peer_message_id: PeerMessageId::new("payment")?,
        request_id: RequestId::new("request")?,
    })?)
}

fn actor(kind: PrincipalKind, id: &str) -> TestResult<CommandPrincipal> {
    Ok(CommandPrincipal::new(kind, PrincipalId::new(id)?))
}

#[tokio::test]
async fn only_one_choice_commits_and_replays_after_reopen() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    let capacity = NonZeroU32::new(1024 * 1024).ok_or("capacity")?;
    let inputs = SessionInputs::open(js.clone(), "demo", capacity).await?;
    let id = stream("demo", "original")?;
    let request = RequestSessionInput::new(RequestSessionInputParams {
        stream: id.clone(),
        now: UnixMillis::new(1),
        expires_at: UnixMillis::new(100),
    });
    let agent = actor(PrincipalKind::Agent, "remy")?;
    let caller = actor(PrincipalKind::Agent, "caller-remy")?;
    assert!(matches!(
        inputs.request(&request, &caller).await,
        Err(TeamServiceError::Denied)
    ));
    let opened = inputs.request(&request, &agent).await?;
    assert_eq!(opened.revision(), Some(1));
    assert_eq!(inputs.request(&request, &agent).await?, opened);
    assert!(matches!(
        inputs.read(&stream("foreign", "original")?).await,
        Err(TeamServiceError::Denied)
    ));
    assert!(inputs.read(&stream("demo", "replacement")?).await.is_err());

    let person = actor(PrincipalKind::Person, "ada")?;
    let answer = |decision| -> TestResult<_> {
        Ok(AnswerSessionInput::new(AnswerSessionInputParams {
            stream: id.clone(),
            expected_revision: NonZeroU64::MIN,
            person_id: PersonId::new("ada")?,
            authorized: true,
            decision,
            now: UnixMillis::new(10),
        }))
    };
    let security = answer(SessionInputDecision::Security)?;
    let decline = answer(SessionInputDecision::Decline)?;
    assert!(matches!(
        inputs.answer(&security, &agent).await,
        Err(TeamServiceError::Denied)
    ));
    let (first, second) = tokio::join!(inputs.answer(&security, &person), inputs.answer(&decline, &person));
    let (winner, receipt) = match (first, second) {
        (Ok(state), Err(TeamServiceError::Conflict)) => (&security, state),
        (Err(TeamServiceError::Conflict), Ok(state)) => (&decline, state),
        _ => return Err("expected one durable winner and one conflict".into()),
    };
    assert_eq!(receipt.revision(), Some(2));
    drop(inputs);
    let reopened = SessionInputs::open(js, "demo", capacity).await?;
    assert_eq!(reopened.read(&id).await?, receipt);
    assert_eq!(reopened.answer(winner, &person).await?, receipt);
    Ok(())
}
