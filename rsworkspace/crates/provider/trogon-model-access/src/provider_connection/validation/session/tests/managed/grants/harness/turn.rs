mod client;
use grpc_nats_micro::{ContentType, status_codec::decode_reply};
use trogon_key_management::test_support::InMemoryKeyManagement;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_proto::model_access::provider_management::v1alpha1::{RunSessionTurnRequest, RunSessionTurnResponse};

use super::*;
use crate::provider_connection::session_rpc::{self, BoundHost, Caller, SessionWorker};

use super::super::super::super::history::JournalKeys;

/// Shared test sealing authority for a Primary completions journal handle.
pub(in crate::provider_connection::validation::session::tests::managed) type CompletionsAuthority =
    Arc<trogon_sealing::KeyManagementSealing<JournalKeys, InMemoryKeyManagement>>;

pub(in crate::provider_connection::validation::session::tests::managed) fn completions_authority(
    tenant: &TenantAccount,
) -> CompletionsAuthority {
    Arc::new(sealing_authority(tenant, PRIMARY_COMPLETIONS_STREAM))
}

pub(in crate::provider_connection::validation::session::tests::managed) async fn no_dispatch(
    _: Arc<dyn HostProviderBackend>,
    _: String,
) -> Result<(), TurnError> {
    panic!("a denied or repeated Session turn reached the host")
}

pub(in crate::provider_connection::validation::session::tests::managed) fn caller(
    session: &ManagedSession,
    routes: &Routes,
) -> Caller {
    Caller {
        tenant: routes.tenant.clone(),
        person: session.history.caller.clone(),
    }
}

/// The connection revision a caller would have read before asking for a turn.
pub(in crate::provider_connection::validation::session::tests::managed) async fn revision(
    routes: &Routes,
    route: &VerifiedReadyRoute,
) -> trogon_decider_runtime::StreamPosition {
    if let Some(revision) = route.oauth_revision {
        return trogon_decider_runtime::StreamPosition::try_new(revision).unwrap();
    }
    let connection = ProviderConnectionId::parse(&route.identity().primary().route.connection_id.value).unwrap();
    let history = &routes.stores.history;
    let subject = history.subject(&routes.tenant, &connection).unwrap();
    history
        .read_history(&subject, &connection)
        .await
        .unwrap()
        .position()
        .unwrap()
}

pub(in crate::provider_connection::validation::session::tests::managed) fn storage(
    session: &ManagedSession,
) -> session_rpc::SessionStorage {
    session_rpc::SessionStorage {
        sessions: session.js.clone(),
        profile: trogon_session_store::SessionStreamProfile::new(
            session.history.codec.stream_name(),
            session.history.key.namespace().clone(),
            1,
        )
        .unwrap(),
        snapshots: "PROVIDER_SESSION_SNAPSHOTS".into(),
        providers: session.js.clone(),
        connections_stream: "MANAGED_SESSION_ROUTE".into(),
        connections_prefix: "model-access.events.provider-connections".into(),
        evidence: trogon_nats::jetstream::ClaimBucket::new("READY").unwrap(),
    }
}

pub(in crate::provider_connection::validation::session::tests::managed) fn bound_guest(
    component: &Arc<ManagedComponent>,
) -> BoundHost {
    BoundHost {
        component: component.clone(),
        lease: host::lease(),
        clock: Arc::new(FixedClock::new()),
        root: WorkspaceRoot::new("/workspace").unwrap(),
    }
}

pub(in crate::provider_connection::validation::session::tests::managed) async fn turn_host(
    session: &ManagedSession,
    routes: &Routes,
    access: &Policy,
    custody: &SessionCustody,
) -> TurnHost {
    turn_host_with(session, routes, access, custody, completions_authority(&routes.tenant)).await
}

/// Open a fresh PrimaryCompletionJournal with the supplied sealing authority.
/// Keeps the Session's live supervisor; never clones another worker's host.
pub(in crate::provider_connection::validation::session::tests::managed) async fn turn_host_with(
    session: &ManagedSession,
    routes: &Routes,
    access: &Policy,
    custody: &SessionCustody,
    authority: CompletionsAuthority,
) -> TurnHost {
    let journal = PrimaryCompletionJournal::open(&session.js, routes.tenant.clone(), authority)
        .await
        .unwrap();
    host_with_journal(session, access, custody, Arc::new(journal))
}

pub(in crate::provider_connection::validation::session::tests::managed) fn host_with_journal(
    session: &ManagedSession,
    access: &Policy,
    custody: &SessionCustody,
    completions: Arc<PrimaryCompletionJournal>,
) -> TurnHost {
    TurnHost {
        outcome_writer: session.history.caller.clone(),
        installed_driver: access.driver.clone(),
        audience: NatsToken::new("model-access").unwrap(),
        supervisor: session.supervisor.clone(),
        custody: custody.client(),
        completions,
    }
}

pub(in crate::provider_connection::validation::session::tests::managed) async fn check(
    session: &ManagedSession,
    routes: &Arc<Routes>,
    access: &Policy,
    custody: &SessionCustody,
) {
    let route = session.verify(routes).await.unwrap();
    let actor = caller(session, routes);
    let id = &route.identity().primary().route.connection_id.value;
    let personal = routes.oauth.is_some();
    let request = TurnRequest {
        project: &route.identity().project_id().value,
        connection: id,
        revision: revision(routes, &route).await,
        id: Uuid::new_v4(),
        text: "hello",
    };
    let host = turn_host(session, routes, access, custody).await;
    // Attach with the host's real store profiles instead of borrowing the
    // provisioning client's stream and snapshot handles.
    let storage = storage(session);
    let (routes, runtime) = storage
        .attach_routes(
            routes.launches.clone(),
            session.history.admission.clone(),
            session.history.codec.clone(),
            routes.oauth.clone(),
        )
        .await
        .unwrap();
    let runtime = &runtime;
    let stream = session
        .js
        .get_stream(session.history.codec.stream_name())
        .await
        .unwrap();
    let count = async || stream.get_info().await.unwrap().state.messages;
    let before = count().await;
    let releases = custody.audit.releases().len();
    let other = Caller {
        tenant: actor.tenant.clone(),
        person: SubjectPrincipal::from_tokens("person", "other").unwrap(),
    };
    let stale = trogon_decider_runtime::StreamPosition::try_new(u64::MAX).unwrap();
    for (caller, invalid) in [
        (&other, request),
        (
            &actor,
            TurnRequest {
                revision: stale,
                ..request
            },
        ),
        (
            &actor,
            TurnRequest {
                project: "wrong",
                ..request
            },
        ),
        (
            &actor,
            TurnRequest {
                connection: "wrong",
                ..request
            },
        ),
    ] {
        assert!(matches!(
            routes
                .execute_turn(runtime, access, caller, invalid, host.clone(), no_dispatch)
                .await,
            Err(TurnError::Denied)
        ));
    }
    let mut unapproved = access.clone();
    unapproved.plan_digest[0] ^= 1;
    assert!(
        routes
            .execute_turn(runtime, &unapproved, &actor, request, host.clone(), no_dispatch)
            .await
            .is_err()
    );
    let mut wrong_host = host.clone();
    wrong_host.installed_driver.version = Some("different".into());
    assert!(matches!(
        routes
            .execute_turn(runtime, access, &actor, request, wrong_host, no_dispatch)
            .await,
        Err(TurnError::Denied)
    ));
    assert!(matches!(
        routes.authorize_worker(runtime, access, &host, &[0; 32]).await,
        Err(TurnError::Denied)
    ));
    routes
        .authorize_worker(runtime, access, &host, &route.launch().product_artifact_digest)
        .await
        .unwrap();
    assert_eq!(count().await, before);
    assert_eq!(custody.audit.releases().len(), releases);

    assert!(matches!(
        routes
            .confirm_completed_turn(runtime, access, &actor, request, host.clone())
            .await,
        Err(TurnError::OutcomeUnknown)
    ));
    assert_eq!(count().await, before);
    assert_eq!(custody.audit.releases().len(), releases);

    let upstream = async {
        if personal {
            return;
        }
        let row = ProviderWire::for_driver(&access.driver);
        let (listener, connector, acceptor) = local_tls_fixture(row.host()).await;
        *routes.turn_transport.lock().unwrap() = Some(ProviderTransport::for_local_tls_fixture(
            row.uri(),
            listener.local_addr().unwrap(),
            ServerName::try_from(row.host()).unwrap(),
            connector,
            Duration::from_secs(10),
        ));
        let (socket, _) = listener.accept().await.unwrap();
        let mut tls = acceptor.accept(socket).await.unwrap();
        let expected = row.body(request.text);
        let (headers, body) = read_request(&mut tls, expected.len()).await;
        assert!(body == expected);
        row.assert_request(&headers, &body, request.text, custody);
        tls.write_all(&row.reply("", 1)).await.unwrap();
        tls.shutdown().await.unwrap();
    };
    let run = async {
        if let Some(component) = &session.guest {
            let client = session.js.client();
            let worker = || SessionWorker {
                routes: routes.clone(),
                runtime: runtime.clone(),
                access: Arc::new(access.clone()),
                host: host.clone(),
                guest: bound_guest(component),
            };
            let (endpoint, http) = if routes.supports_messages(&access.model) {
                let (endpoint, http) = client::test_endpoint(&actor).await;
                let native = SessionWorker::install(vec![worker()], &client, Some(endpoint))
                    .await
                    .unwrap();
                let (stop, shutdown) = tokio::sync::oneshot::channel();
                let server = tokio_util::task::AbortOnDropHandle::new(tokio::spawn(native.run_until(async move {
                    let _ = shutdown.await;
                })));
                http.native(request).await;
                stop.send(()).unwrap();
                server.await.unwrap().unwrap();
                assert_eq!(count().await, before);
                assert_eq!(custody.audit.releases().len(), releases);
                let (endpoint, http) = client::test_endpoint(&actor).await;
                (Some(endpoint.with_session_turns()), Some(http))
            } else {
                (None, None)
            };
            let service = SessionWorker::install(vec![worker()], &client, endpoint).await.unwrap();
            let (stop, shutdown) = tokio::sync::oneshot::channel();
            let host_task = tokio_util::task::AbortOnDropHandle::new(tokio::spawn(service.run_until(async move {
                let _ = shutdown.await;
            })));
            if let Some(http) = http {
                http.count(request, &access.model).await;
                assert_eq!(count().await, before);
                http.stream(request, &access.model).await;
            }
            let query = RunSessionTurnRequest {
                parent_node_id: request.project.into(),
                connection_id: request.connection.into(),
                expected_revision: request.revision.as_u64(),
                turn_id: request.id.to_string(),
                prompt: request.text.into(),
            };
            for _ in 0..2 {
                let subject = format!(
                    "{}.model_access.v1.{}.ProviderSessionService.RunSessionTurn",
                    actor.tenant, actor.person
                );
                let inbox = format!(
                    "_INBOX.{}.{}.connection.{}",
                    actor.tenant,
                    actor.person,
                    Uuid::new_v4().simple()
                );
                let mut replies = client.subscribe(inbox.clone()).await.unwrap();
                client
                    .publish_with_reply(subject, inbox, buffa::Message::encode_to_vec(&query).into())
                    .await
                    .unwrap();
                let reply = replies.next().await.unwrap();
                let response: RunSessionTurnResponse =
                    decode_reply(reply.headers.as_ref(), &reply.payload, ContentType::Protobuf).unwrap();
                assert!(session_rpc::matches(&query, &response));
                assert_eq!(response.text, "hi");
                assert_eq!(response.model, route.identity().primary_model_name());
            }
            stop.send(()).unwrap();
            host_task.await.unwrap().unwrap();
        } else {
            let scenario = if routes.oauth.as_ref().is_some_and(|oauth| oauth.route.streaming()) {
                "oauth-stream"
            } else {
                "host"
            };
            // Simulate a lost host acknowledgement after durable completion.
            let lost = routes
                .execute_turn(
                    runtime,
                    access,
                    &actor,
                    request,
                    host.clone(),
                    |backend, text| async move {
                        assert_eq!(text, "hello");
                        host::deliver(backend, None, host::lease(), scenario, &tokio::sync::Notify::new()).await;
                        Err(TurnError::OutcomeUnknown)
                    },
                )
                .await;
            assert!(matches!(lost, Err(TurnError::OutcomeUnknown)));
        }
    };
    timeout(Duration::from_secs(35), async { tokio::join!(run, upstream) })
        .await
        .unwrap();
    let replay = routes
        .execute_turn(runtime, access, &actor, request, host.clone(), no_dispatch)
        .await
        .unwrap();
    assert_eq!(replay.model, route.identity().primary_model_name());
    assert_eq!(replay.text, "hi");
    let confirmed = routes
        .confirm_completed_turn(runtime, access, &actor, request, host.clone())
        .await
        .unwrap();
    assert_eq!(confirmed.text, replay.text);
    assert_eq!(confirmed.model, replay.model);
    for invalid in [
        TurnRequest {
            text: "different",
            ..request
        },
        TurnRequest {
            revision: stale,
            ..request
        },
        TurnRequest {
            id: Uuid::new_v4(),
            ..request
        },
    ] {
        assert!(
            routes
                .confirm_completed_turn(runtime, access, &actor, invalid, host.clone())
                .await
                .is_err()
        );
    }
    assert!(
        routes
            .confirm_completed_turn(runtime, access, &other, request, host.clone())
            .await
            .is_err()
    );
    let changed = TurnRequest {
        text: "different",
        ..request
    };
    assert!(matches!(
        routes
            .execute_turn(runtime, access, &actor, changed, host, no_dispatch)
            .await,
        Err(TurnError::Denied)
    ));
    assert_eq!(count().await, before + 3);
    assert_eq!(custody.audit.releases().len(), releases + usize::from(!personal));
}
