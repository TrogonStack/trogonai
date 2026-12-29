//! Exercise `execute_managed_turn` / `confirm_managed_turn` over the TLS broker,
//! real protected turn approvals, history, and the existing turn harness.

use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use tokio::io::AsyncWriteExt;
use tokio::time::timeout;
use tokio_rustls::rustls::pki_types::ServerName;
use trogon_session_store::SessionStreamProfile;
use uuid::Uuid;

use super::super::{Check, Endpoint, run_managed_session};
use super::{
    ApprovedPrimaryAccess as Policy, Broker, ManagedSession, Routes, grants, plan, provider_wire::ProviderWire, *,
};
use crate::provider_connection::{
    session_rpc::Caller,
    transport::{ProviderTransport, tests::custody_tests::SessionCustody, tests::read_request},
    validation::{
        issuer::tests::local_tls_fixture,
        session::{
            ApprovedTurn, AttemptApprovals, GrantError, ManagedTurnCall, ManagedTurnDriveParts, SupervisedSessionScope,
            TurnAccessPins, TurnError, TurnHost, TurnRequest, managed_turn_pins,
        },
    },
};

#[tokio::test]
async fn approved_managed_turn_seals_confirms_and_refuses_altered_or_revoked_over_tls() {
    let broker = Broker::start().await;
    Box::pin(run_managed_session(
        None,
        Endpoint::OpenAi,
        Check::ApprovedTurn(&broker),
    ))
    .await;
}

#[tokio::test]
#[ignore = "requires the official durable-bound-embed component and its provenance"]
async fn approved_managed_turn_rpc_uses_the_authenticated_owner_and_rechecks_approval() {
    let broker = Broker::start().await;
    Box::pin(run_managed_session(
        Some(super::super::measured_guest()),
        Endpoint::OpenAi,
        Check::ApprovedTurn(&broker),
    ))
    .await;
}

async fn rpc_turn(
    client: &async_nats::Client,
    actor: &Caller,
    turn: TurnRequest<'_>,
    text: &str,
) -> Result<String, grpc_nats_micro::ReplyError> {
    use buffa::Message as _;
    use futures_util::StreamExt as _;
    use grpc_nats_micro::{ContentType, status_codec::decode_reply};
    use trogonai_proto::model_access::provider_management::v1alpha1::{RunSessionTurnRequest, RunSessionTurnResponse};
    let query = RunSessionTurnRequest {
        parent_node_id: turn.project.into(),
        connection_id: turn.connection.into(),
        expected_revision: turn.revision.as_u64(),
        turn_id: turn.id.to_string(),
        prompt: text.into(),
    };
    let subject = format!(
        "{}.model_access.v1.{}.ProviderSessionService.RunSessionTurn",
        actor.tenant, actor.person
    );
    let inbox = format!(
        "_INBOX.{}.{}.guest-handoff.{}",
        actor.tenant,
        actor.person,
        Uuid::new_v4().simple()
    );
    let mut replies = client.subscribe(inbox.clone()).await.unwrap();
    client
        .publish_with_reply(subject, inbox, query.encode_to_vec().into())
        .await
        .unwrap();
    let message = timeout(Duration::from_secs(30), replies.next()).await.unwrap().unwrap();
    assert_eq!(message.status, None, "expected a response from the installed Session");
    let reply: RunSessionTurnResponse =
        decode_reply(message.headers.as_ref(), &message.payload, ContentType::Protobuf)?;
    assert!(crate::provider_connection::session_rpc::matches(&query, &reply));
    Ok(reply.text)
}

fn expiry() -> u64 {
    (SystemTime::now() + AUTHORITY_LIFETIME)
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis()
        .try_into()
        .unwrap()
}

fn call<'a>(
    access: &'a Policy,
    approval: ApprovedTurn,
    caller: &'a Caller,
    request: TurnRequest<'a>,
    host: TurnHost,
) -> ManagedTurnCall<'a> {
    ManagedTurnCall {
        access,
        approval,
        caller,
        request,
        host,
    }
}

/// Approved delivery seals one completion; confirm never redispatches; an altered
/// prompt and a revoked turn approval are refused.
pub(super) async fn check(
    session: &ManagedSession,
    routes: &Arc<Routes>,
    access: &Policy,
    custody: &SessionCustody,
    broker: &Broker,
) {
    let route = session.verify(routes).await.unwrap();
    let actor = grants::harness::turn::caller(session, routes);
    let connection = &route.identity().primary().route.connection_id.value;
    let request = TurnRequest {
        project: &route.identity().project_id().value,
        connection,
        revision: grants::harness::turn::revision(routes, &route).await,
        id: Uuid::new_v4(),
        text: "hello",
    };
    let outcome_writer = plan::outcome_writer();
    let mut host = grants::harness::turn::turn_host(session, routes, access, custody).await;
    host.outcome_writer = outcome_writer.clone();

    let pins = managed_turn_pins(ManagedTurnDriveParts {
        actor: &actor,
        outcome_writer: outcome_writer.clone(),
        key: session.history.key.clone(),
        plan_digest: access.plan_digest,
        execution_attempt_id: plan::ATTEMPT_ID,
        started_digest: route.launch().start_digest,
        request_id: request.id,
        prompt_text: request.text,
    })
    .unwrap();
    let turn_access = TurnAccessPins {
        tenant: routes.tenant.clone(),
        pins,
    };
    let issuer = AttemptApprovals::open(&broker.turn_issuer().await, routes.tenant.clone())
        .await
        .unwrap();
    let reader = AttemptApprovals::open(&broker.approval_reader().await, routes.tenant.clone())
        .await
        .unwrap();
    assert!(reader.watch_turn(turn_access.clone()).await.is_err());
    let revision = issuer.approve_turn(&turn_access, expiry()).await.unwrap();
    let approval = reader.watch_turn(turn_access.clone()).await.unwrap();
    // Retain a second watch so revocation can withdraw a still-held lease.
    let retained = reader.watch_turn(turn_access.clone()).await.unwrap();

    let profile = SessionStreamProfile::new(
        super::super::history::SESSION_STREAM,
        session.history.key.namespace().clone(),
        1,
    )
    .unwrap();
    let supervised = SupervisedSessionScope {
        tenant: routes.tenant.clone(),
        key: session.history.key.clone(),
        caller: plan::launch_owner(),
    }
    .open(
        &profile,
        session.js.clone(),
        super::super::history::SESSION_SNAPSHOTS,
        session.history.owners.clone(),
        session.history.codec.clone(),
    )
    .await
    .unwrap();

    let stream = session
        .js
        .get_stream(super::super::history::SESSION_STREAM)
        .await
        .unwrap();
    let count = async || stream.get_info().await.unwrap().state.messages;
    let before = count().await;
    let releases = custody.audit.releases().len();

    let row = ProviderWire::for_driver(&access.driver);
    let (listener, connector, acceptor) = local_tls_fixture(row.host()).await;
    *routes.turn_transport.lock().unwrap() = Some(ProviderTransport::for_local_tls_fixture(
        row.uri(),
        listener.local_addr().unwrap(),
        ServerName::try_from(row.host()).unwrap(),
        connector,
        Duration::from_secs(10),
    ));
    let upstream = async {
        let (socket, _) = listener.accept().await.unwrap();
        let mut tls = acceptor.accept(socket).await.unwrap();
        let expected = row.body(request.text);
        let (headers, body) = read_request(&mut tls, expected.len()).await;
        assert_eq!(body.len(), expected.len());
        row.assert_request(&headers, &body, request.text, custody);
        tls.write_all(&row.reply("", 1)).await.unwrap();
        tls.shutdown().await.unwrap();
    };
    if let Some(component) = &session.guest {
        use crate::provider_connection::session_rpc::ManagedSessionWorker;
        use grpc_nats_micro::ReplyError;
        let config = broker.owner_config();
        let client = trogon_nats::connect_once(&config, config.auth.clone(), Duration::from_secs(5))
            .await
            .unwrap();
        let relay = broker.relay().await;
        let worker = ManagedSessionWorker {
            routes: routes.clone(),
            runtime: supervised,
            access: Arc::new(access.clone()),
            approvals: reader,
            host,
            guest: grants::harness::turn::bound_guest(component),
        };
        let service = ManagedSessionWorker::install(vec![worker], &client).await.unwrap();
        let (stop, shutdown) = tokio::sync::oneshot::channel();
        let run = tokio_util::task::AbortOnDropHandle::new(tokio::spawn(service.run_until(async move {
            let _ = shutdown.await;
        })));
        let denied = |result| matches!(result,Err(ReplyError::Service(fault)) if fault.status().code==7);
        // Direct RPCs must not wait for a future Team approval, even when
        // a different turn has a grant for exactly the same prompt.
        let missing = TurnRequest {
            id: Uuid::new_v4(),
            ..request
        };
        let unapproved = timeout(Duration::from_secs(4), rpc_turn(&relay, &actor, missing, request.text))
            .await
            .expect("direct RPC waited for enrollment");
        assert!(denied(unapproved));
        assert!(denied(rpc_turn(&relay, &actor, request, "changed").await));
        assert_eq!(count().await, before);
        assert_eq!(custody.audit.releases().len(), releases);
        let (reply, ()) = timeout(Duration::from_secs(40), async {
            tokio::join!(rpc_turn(&relay, &actor, request, request.text), upstream)
        })
        .await
        .unwrap();
        assert_eq!(reply.unwrap(), "hi");
        assert_eq!(rpc_turn(&relay, &actor, request, request.text).await.unwrap(), "hi");
        issuer.revoke_turn(&turn_access, revision).await.unwrap();
        timeout(Duration::from_secs(5), retained.withdrawn()).await.unwrap();
        assert!(denied(rpc_turn(&relay, &actor, request, request.text).await));
        assert_eq!(count().await, before + 3);
        assert_eq!(custody.audit.releases().len(), releases + 1);
        stop.send(()).unwrap();
        run.await.unwrap().unwrap();
        return;
    }
    let run = async {
        let delivered = routes
            .execute_managed_turn(
                &supervised,
                call(access, approval, &actor, request, host.clone()),
                |backend, text| async move {
                    assert_eq!(text, "hello");
                    grants::harness::host::deliver(
                        backend,
                        None,
                        grants::harness::host::lease(),
                        "host",
                        &tokio::sync::Notify::new(),
                    )
                    .await;
                    Ok(())
                },
            )
            .await
            .unwrap();
        assert_eq!(delivered.model, route.identity().primary_model_name());
        assert_eq!(delivered.text, "hi");
    };
    timeout(Duration::from_secs(35), async { tokio::join!(run, upstream) })
        .await
        .unwrap();
    assert_eq!(count().await, before + 3);
    assert_eq!(custody.audit.releases().len(), releases + 1);

    // Confirmation reuses the sealed journal entry and never redispatches.
    let confirmed = routes
        .confirm_managed_turn(
            &supervised,
            call(
                access,
                reader.watch_turn(turn_access.clone()).await.unwrap(),
                &actor,
                request,
                host.clone(),
            ),
        )
        .await
        .unwrap();
    assert_eq!(confirmed.text, "hi");
    assert_eq!(confirmed.model, route.identity().primary_model_name());
    assert_eq!(count().await, before + 3);
    assert_eq!(custody.audit.releases().len(), releases + 1);

    let replay = routes
        .execute_managed_turn(
            &supervised,
            call(
                access,
                reader.watch_turn(turn_access.clone()).await.unwrap(),
                &actor,
                request,
                host.clone(),
            ),
            grants::harness::turn::no_dispatch,
        )
        .await
        .unwrap();
    assert_eq!(replay.text, "hi");
    assert_eq!(count().await, before + 3);
    assert_eq!(custody.audit.releases().len(), releases + 1);

    let altered = TurnRequest {
        text: "different",
        ..request
    };
    assert!(matches!(
        routes
            .execute_managed_turn(
                &supervised,
                call(
                    access,
                    reader.watch_turn(turn_access.clone()).await.unwrap(),
                    &actor,
                    altered,
                    host.clone(),
                ),
                grants::harness::turn::no_dispatch,
            )
            .await,
        Err(TurnError::Denied)
    ));

    issuer.revoke_turn(&turn_access, revision).await.unwrap();
    timeout(Duration::from_secs(5), retained.withdrawn()).await.unwrap();
    assert!(matches!(
        reader.watch_turn(turn_access).await,
        Err(GrantError::Revoked | GrantError::Expired)
    ));
    assert!(matches!(
        routes
            .execute_managed_turn(
                &supervised,
                call(access, retained, &actor, request, host),
                grants::harness::turn::no_dispatch,
            )
            .await,
        Err(TurnError::Denied)
    ));
    assert_eq!(count().await, before + 3);
    assert_eq!(custody.audit.releases().len(), releases + 1);
}
