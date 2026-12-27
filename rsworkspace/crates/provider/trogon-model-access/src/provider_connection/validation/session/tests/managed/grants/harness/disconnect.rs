//! A provider disconnect that arrives once the provider already holds the request.
//! The provider may still finish its reply. The Session must not accept it, then or later.

use std::sync::atomic::AtomicBool;

use tokio::sync::Notify;

use super::*;

/// Drive public Session turns whose reply pauses between its first and last bytes.
pub(in crate::provider_connection::validation::session::tests::managed) async fn during_reply(
    session: &ManagedSession,
    routes: &Arc<Routes>,
    access: &Policy,
    custody: &SessionCustody,
    disconnect: impl Future<Output = ()>,
) {
    // The same paused reply is accepted while the connection stays live.
    paused_reply(session, routes, access, custody, None::<std::future::Ready<()>>).await;
    paused_reply(session, routes, access, custody, Some(disconnect)).await;
}

async fn paused_reply(
    session: &ManagedSession,
    routes: &Arc<Routes>,
    access: &Policy,
    custody: &SessionCustody,
    disconnect: Option<impl Future<Output = ()>>,
) {
    let live = disconnect.is_none();
    let row = ProviderWire::for_driver(&access.driver);
    let route = session.verify(routes).await.unwrap();
    let actor = turn::caller(session, routes);
    let request = TurnRequest {
        project: &route.identity().project_id().value,
        connection: &route.identity().primary().route.connection_id.value,
        revision: turn::revision(routes, &route).await,
        id: Uuid::new_v4(),
        text: "hello",
    };
    let host = turn::turn_host(session, routes, access, custody).await;
    let (listener, connector, acceptor) = local_tls_fixture(row.host()).await;
    *routes.turn_transport.lock().unwrap() = Some(ProviderTransport::for_local_tls_fixture(
        row.uri(),
        listener.local_addr().unwrap(),
        ServerName::try_from(row.host()).unwrap(),
        connector,
        Duration::from_secs(10),
    ));
    let count = async |stream: &str| {
        let stream = session.js.get_stream(stream).await.unwrap();
        stream.get_info().await.unwrap().state.messages
    };
    let facts = count(SESSION_STREAM).await;
    let sealed = count(PRIMARY_COMPLETIONS_STREAM).await;
    let releases = custody.audit.releases().len();

    let (started, disconnected) = (Notify::new(), Notify::new());
    let upstream = async {
        let (socket, _) = listener.accept().await.unwrap();
        let mut stream = acceptor.accept(socket).await.unwrap();
        let (headers, body) = read_request(&mut stream, row.body(request.text).len()).await;
        row.assert_request(&headers, &body, request.text, custody);
        let reply = row.reply("", 1);
        let (head, tail) = reply.split_at(row.first_text_end(&reply));
        stream.write_all(head).await.unwrap();
        stream.flush().await.unwrap();
        disconnected.notified().await;
        // The host may stop reading as soon as it learns of the disconnect.
        let _ = stream.write_all(tail).await;
        let _ = stream.shutdown().await;
    };
    let finished = AtomicBool::new(false);
    let run = routes.execute_turn(
        &session.history.runtime,
        access,
        &actor,
        request,
        host.clone(),
        |backend, text| {
            let (started, finished) = (&started, &finished);
            async move {
                let prompt = || prompt(ModelId::new(row.model_name()).unwrap());
                assert!(matches!(prompt().messages.as_slice(), [Message::User { content, .. }] if *content == text));
                let admission = Admission(AtomicUsize::new(0));
                let mut events = backend.stream_admitted(prompt(), &admission).await.unwrap();
                if row.streams() {
                    assert!(matches!(events.next().await, Some(Ok(StreamEvent::Content(text))) if text == "hi"));
                }
                started.notify_one();
                while let Some(event) = events.next().await {
                    if matches!(event, Ok(StreamEvent::Finished(_))) {
                        finished.store(true, Ordering::SeqCst);
                    }
                }
                assert!(backend.stream_admitted(prompt(), &admission).await.is_err());
                assert_eq!(admission.0.load(Ordering::SeqCst), 1);
                // A host that wrongly reports delivery must not make the reply count.
                Ok(())
            }
        },
    );
    let withdraw = async {
        started.notified().await;
        if let Some(disconnect) = disconnect {
            disconnect.await;
        }
        disconnected.notify_one();
    };
    let (outcome, (), ()) = timeout(Duration::from_secs(30), async { tokio::join!(run, upstream, withdraw) })
        .await
        .unwrap();

    if live {
        assert_eq!(outcome.unwrap().text, "hi");
        assert!(finished.load(Ordering::SeqCst));
        assert_eq!(count(SESSION_STREAM).await, facts + 3);
        assert_eq!(count(PRIMARY_COMPLETIONS_STREAM).await, sealed + 1);
        return;
    }
    // Only the prompt and the started generation were recorded, never an answer.
    assert_eq!(count(SESSION_STREAM).await, facts + 2, "{:?}", row.protocol());
    assert_eq!(count(PRIMARY_COMPLETIONS_STREAM).await, sealed, "{:?}", row.protocol());
    assert!(!finished.load(Ordering::SeqCst), "{:?}", row.protocol());
    assert!(matches!(outcome, Err(TurnError::OutcomeUnknown)));

    // A retry of the same turn neither returns the reply nor asks the provider again.
    assert!(matches!(
        routes
            .execute_turn(
                &session.history.runtime,
                access,
                &actor,
                request,
                host,
                turn::no_dispatch
            )
            .await,
        Err(TurnError::Denied)
    ));
    assert_eq!(count(SESSION_STREAM).await, facts + 2);
    assert_eq!(count(PRIMARY_COMPLETIONS_STREAM).await, sealed);
    assert_eq!(custody.audit.releases().len(), releases + 1);
}

/// The reply is complete and sealed, but the Session has not confirmed it when the disconnect lands.
pub(in crate::provider_connection::validation::session::tests::managed) async fn before_confirmation(
    session: &ManagedSession,
    routes: &Arc<Routes>,
    access: &Policy,
    custody: &SessionCustody,
    disconnect: impl Future<Output = ()>,
) {
    unconfirmed_reply(
        session,
        routes,
        access,
        custody,
        Some(disconnect),
        None::<(RevocationTiming, std::future::Ready<()>)>,
    )
    .await;
}

/// The stores that prove the credential go down as the reply ends. That is not a disconnect,
/// so the paid reply is kept and the grant can still settle it once they return.
pub(in crate::provider_connection::validation::session::tests::managed) async fn during_outage(
    session: &ManagedSession,
    routes: &Arc<Routes>,
    access: &Policy,
    custody: &SessionCustody,
) {
    unconfirmed_reply(
        session,
        routes,
        access,
        custody,
        None::<std::future::Ready<()>>,
        None::<(RevocationTiming, std::future::Ready<()>)>,
    )
    .await;
}

/// A provider connection revoked after authority returns, between staging a retained
/// reply and confirming it, must keep that reply out of the Session.
pub(in crate::provider_connection::validation::session::tests::managed) async fn during_outage_with_revocation(
    session: &ManagedSession,
    routes: &Arc<Routes>,
    access: &Policy,
    custody: &SessionCustody,
    revoke: impl Future<Output = ()>,
) {
    unconfirmed_reply(
        session,
        routes,
        access,
        custody,
        None::<std::future::Ready<()>>,
        Some((RevocationTiming::BetweenStageAndConfirmation, revoke)),
    )
    .await;
}

/// A provider connection revoked while Session authority is unavailable must keep
/// the retained reply out of the Session once authority recovers.
pub(in crate::provider_connection::validation::session::tests::managed) async fn revoked_while_authority_unavailable(
    session: &ManagedSession,
    routes: &Arc<Routes>,
    access: &Policy,
    custody: &SessionCustody,
    revoke: impl Future<Output = ()>,
) {
    unconfirmed_reply(
        session,
        routes,
        access,
        custody,
        None::<std::future::Ready<()>>,
        Some((RevocationTiming::WhileAuthorityUnavailable, revoke)),
    )
    .await;
}

#[derive(Clone, Copy)]
enum RevocationTiming {
    WhileAuthorityUnavailable,
    BetweenStageAndConfirmation,
}

async fn unconfirmed_reply<D, R>(
    session: &ManagedSession,
    routes: &Arc<Routes>,
    access: &Policy,
    custody: &SessionCustody,
    disconnect: Option<D>,
    revoke: Option<(RevocationTiming, R)>,
) where
    D: Future<Output = ()>,
    R: Future<Output = ()>,
{
    let mut revoke = revoke;
    let row = ProviderWire::for_driver(&access.driver);
    let host = turn::turn_host(session, routes, access, custody).await;
    let issue = async || {
        let grant = routes
            .issue_primary(
                &session.history.runtime,
                &session.history.caller,
                &session.history.key,
                "attempt",
                &session.digest,
                access,
            )
            .await
            .unwrap();
        Arc::new(grant)
    };
    let grant = issue().await;
    let fresh = issue().await;
    let bind = |grant: &Arc<_>| {
        PrimaryGrant::bind_primary(
            grant,
            PrimaryHostOperation {
                turn_id: "recover".into(),
                outcome_writer: host.outcome_writer.clone(),
                completions: host.completions.clone(),
                installed_driver: host.installed_driver.clone(),
                supervisor: host.supervisor.clone(),
                audience: host.audience.clone(),
                custody: host.custody.clone(),
            },
        )
        .unwrap()
    };
    let (mut retained, replacement) = (bind(&grant), bind(&fresh));
    let (listener, connector, acceptor) = local_tls_fixture(row.host()).await;
    *grant.transport.lock().unwrap() = Some(ProviderTransport::for_local_tls_fixture(
        row.uri(),
        listener.local_addr().unwrap(),
        ServerName::try_from(row.host()).unwrap(),
        connector,
        Duration::from_secs(10),
    ));
    let upstream = async {
        let (socket, _) = listener.accept().await.unwrap();
        let mut stream = acceptor.accept(socket).await.unwrap();
        let (headers, body) = read_request(&mut stream, row.body("hello").len()).await;
        row.assert_request(&headers, &body, "hello", custody);
        stream.write_all(&row.reply("", 1)).await.unwrap();
        stream.shutdown().await.unwrap();
    };
    let count = async |stream: &str| {
        let stream = session.js.get_stream(stream).await.unwrap();
        stream.get_info().await.unwrap().state.messages
    };
    let facts = count(SESSION_STREAM).await;
    let sealed = count(PRIMARY_COMPLETIONS_STREAM).await;
    let admission = Admission(AtomicUsize::new(0));
    let model = ModelId::new(row.model_name()).unwrap();
    let (events, ()) = timeout(Duration::from_secs(15), async {
        tokio::join!(retained.stream_admitted(prompt(model), &admission), upstream)
    })
    .await
    .unwrap();
    let mut events = events.unwrap();
    assert!(matches!(events.next().await, Some(Ok(StreamEvent::Content(text))) if text == "hi"));
    let timing = revoke.as_ref().map(|(timing, _)| *timing);
    if disconnect.is_some() || timing.is_some() {
        session.history.set_sealing_admission(TestAdmission::Paused);
    } else {
        session.js.delete_stream(CUSTODY_STREAM).await.unwrap();
    }
    assert!(matches!(
        events.next().await,
        Some(Err(ProviderError::OutcomeUnknown(_)))
    ));
    if matches!(timing, Some(RevocationTiming::WhileAuthorityUnavailable))
        && let Some((_, revocation)) = revoke.take()
    {
        revocation.await;
    }
    session.history.set_sealing_admission(TestAdmission::Enabled);
    assert!(events.next().await.is_none());
    // The paid reply is kept for recovery, which only live authority may use.
    assert_eq!(count(PRIMARY_COMPLETIONS_STREAM).await, sealed + 1);
    assert_eq!(count(SESSION_STREAM).await, facts);

    if matches!(timing, Some(RevocationTiming::WhileAuthorityUnavailable)) {
        for recovered in [
            retained.reconcile_completion().await,
            replacement.recover_completion().await,
        ] {
            assert!(matches!(
                recovered,
                Err(SessionError::SourceChanged | SessionError::AuthorityWithdrawn)
            ));
        }
        assert_eq!(count(SESSION_STREAM).await, facts);
        return;
    }

    if let Some((_, revocation)) = revoke {
        let gate = Arc::new(crate::provider_connection::validation::session::CompletionGate::new());
        retained.set_completion_gate(gate.clone());
        let reconcile = retained.reconcile_completion();
        let (reconciled, ()) = tokio::join!(reconcile, async {
            gate.staged.notified().await;
            revocation.await;
            gate.continue_after_stage.notify_one();
        });
        assert_eq!(count(SESSION_STREAM).await, facts);
        assert!(matches!(
            reconciled,
            Err(SessionError::SourceChanged | SessionError::AuthorityWithdrawn)
        ));
        let recovered = replacement.recover_completion().await;
        assert!(matches!(
            recovered,
            Err(SessionError::SourceChanged | SessionError::AuthorityWithdrawn)
        ));
        assert_eq!(count(SESSION_STREAM).await, facts);
        return;
    }

    let Some(disconnect) = disconnect else {
        for store in [None, Some(PROVIDER_VALIDATION_STREAM)] {
            if let Some(store) = store {
                session.js.delete_stream(store).await.unwrap();
            }
            assert!(matches!(
                retained.reconcile_completion().await,
                Err(SessionError::AppendUnknown)
            ));
        }
        assert_eq!(count(SESSION_STREAM).await, facts);
        return;
    };
    disconnect.await;
    let reconciled = retained.reconcile_completion().await;
    assert_eq!(count(SESSION_STREAM).await, facts, "{:?}", row.protocol());
    assert!(matches!(reconciled, Err(SessionError::AuthorityWithdrawn)));
    assert!(matches!(
        replacement.recover_completion().await,
        Err(SessionError::AuthorityWithdrawn)
    ));
    assert_eq!(count(SESSION_STREAM).await, facts);
}
