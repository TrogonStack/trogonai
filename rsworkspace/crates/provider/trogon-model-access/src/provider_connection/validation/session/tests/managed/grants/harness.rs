pub(in crate::provider_connection::validation::session::tests::managed) mod disconnect;
pub(in crate::provider_connection::validation::session::tests::managed) mod host;
pub(in crate::provider_connection::validation::session::tests::managed) mod turn;

use std::sync::atomic::{AtomicUsize, Ordering};

use buffa::Message as _;
use futures_util::StreamExt;
use tokio::{io::AsyncWriteExt, time::timeout};
use tokio_rustls::rustls::pki_types::ServerName;
use trogon_credential_domain::AuditCorrelationId;
use trogon_session_store::{AssistantOutcome, AssistantOutcomeCommand, SessionError};
use trogonai_harness_contracts::provider::{
    ProviderAdmission, ProviderAdmissionError, ProviderError, ProviderRequest, StreamEvent, ToolChoice,
};
use trogonai_harness_gateway::HostProviderBackend;
use trogonai_harness_types::{Message, ModelId};

use super::super::super::history::{SESSION_STREAM, sealing_authority};
use super::*;
use crate::provider_connection::{
    transport::{ProviderTransport, tests::read_request},
    validation::issuer::tests::local_tls_fixture,
};

struct Admission(AtomicUsize);

impl ProviderAdmission for Admission {
    fn admit(&self) -> Result<(), ProviderAdmissionError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

/// Fill the Session stream so reads still succeed and the next append is refused.
async fn set_session_full(session: &ManagedSession, full: bool) {
    let mut stream = session.js.get_stream(SESSION_STREAM).await.unwrap();
    let info = stream.info().await.unwrap();
    let mut config = info.config.clone();
    config.max_messages = if full {
        info.state.messages.try_into().unwrap()
    } else {
        1024
    };
    session.js.update_stream(config).await.unwrap();
}

struct Refuse;
impl ProviderAdmission for Refuse {
    fn admit(&self) -> Result<(), ProviderAdmissionError> {
        Err(ProviderAdmissionError::Refused("withdrawn".into()))
    }
}

fn prompt(model: ModelId) -> ProviderRequest {
    ProviderRequest {
        model,
        messages: vec![Message::User {
            content: "hello".into(),
            images: vec![],
        }],
        tools: vec![],
        selected_dynamic: vec![],
        tool_choice: ToolChoice::None,
        options: Default::default(),
        images: Default::default(),
    }
}

pub(super) async fn check_backend(
    session: &ManagedSession,
    routes: &Arc<Routes>,
    policy: &Policy,
    custody: &SessionCustody,
) {
    let issue = async || {
        Arc::new(
            routes
                .issue_primary(
                    &session.history.runtime,
                    &session.history.caller,
                    &session.history.key,
                    "attempt",
                    &session.digest,
                    policy,
                )
                .await
                .unwrap(),
        )
    };
    let grant = issue().await;
    let row = ProviderWire::for_driver(&policy.driver);
    let (model, host, uri) = (row.model_name(), row.host(), row.uri());
    let prompt = || prompt(ModelId::new(&model).unwrap());
    // Journal writes must remain available while Session sealing is paused.
    let authority = Arc::new(sealing_authority(&routes.tenant, PRIMARY_COMPLETIONS_STREAM));
    let operation = async |turn: &str| {
        let journal = PrimaryCompletionJournal::open(&session.js, routes.tenant.clone(), authority.clone())
            .await
            .unwrap();
        PrimaryHostOperation {
            turn_id: turn.to_owned(),
            outcome_writer: session.history.caller.clone(),
            installed_driver: policy.driver.clone(),
            supervisor: session.supervisor.clone(),
            audience: policy.audience.clone(),
            custody: custody.client(),
            completions: Arc::new(journal),
        }
    };
    let mut wrong = operation("complete").await;
    wrong.installed_driver.version = Some("2".into());
    assert!(matches!(grant.bind_primary(wrong), Err(GrantError::Denied)));
    let mut wrong = operation("complete").await;
    wrong.installed_driver.definition_digest.get_or_insert_default().value[0] ^= 1;
    assert!(matches!(grant.bind_primary(wrong), Err(GrantError::Denied)));
    assert!(matches!(
        grant.bind_primary(operation("absent").await),
        Err(GrantError::Denied)
    ));

    let refused = grant.bind_primary(operation("complete").await).unwrap();
    assert!(refused.recover_completion().await.unwrap().is_none());
    assert!(matches!(
        refused.stream_admitted(prompt(), &Refuse).await,
        Err(ProviderError::Unauthorized(_))
    ));
    custody.assert_only_validation();

    let evidence = async || {
        session
            .history
            .runtime
            .authorize_ready_evidence(
                &session.history.caller,
                &session.history.key,
                "attempt",
                &session.digest,
            )
            .await
            .unwrap()
            .unwrap()
    };
    let cancelled = grant.primary_invocation_id("cancelled").unwrap();
    let bytes = wire::FailAssistantMessage {
        session_id: session.history.key.session_id().into(),
        message_id: cancelled.to_string(),
        turn_id: "cancelled".into(),
        reason: wire::AssistantMessageFailureReason::Cancelled.into(),
        ..Default::default()
    }
    .encode_to_vec();
    session
        .history
        .runtime
        .record_assistant_outcome(
            &session.history.caller,
            &session.history.key,
            "attempt",
            &session.digest,
            AssistantOutcomeCommand::Fail(&bytes),
        )
        .await
        .unwrap();
    assert_eq!(
        evidence().await.assistant_outcome(&cancelled.to_string()),
        Some(AssistantOutcome::Failed)
    );
    // The recorded prompt, so only the cancellation can refuse it.
    let request = row.body("test");
    let cancelled_request = PrimaryInvocation {
        id: cancelled,
        body: &request,
    };
    let proof = session
        .supervisor
        .prove_primary(grant.ticket(), policy.audience(), &cancelled_request)
        .await
        .unwrap();
    assert!(matches!(
        grant.admit(&cancelled_request, &proof).await,
        Err(GrantError::Denied)
    ));
    assert!(matches!(
        issue().await.primary_invocation_id("cancelled"),
        Err(GrantError::Denied)
    ));
    custody.assert_only_validation();

    for turn in [
        "host",
        "host-withdraw",
        "host-interrupt",
        "complete",
        "recover",
        "restart",
        "oversize",
        "withdraw",
    ] {
        if turn == "host-interrupt" && session.guest.is_none() {
            continue;
        }
        // Provider grants are capped, so one grant cannot span every turn on a loaded host.
        let grant = issue().await;
        let id = grant.primary_invocation_id(turn).unwrap();
        let bound = Arc::new(grant.bind_primary(operation(turn).await).unwrap());
        let backend: Arc<dyn HostProviderBackend> = bound.clone();
        assert_eq!(backend.models().await.unwrap(), vec![prompt().model]);
        let admission = Admission(AtomicUsize::new(0));
        let before = custody.audit.releases().len();
        for mutation in 0..6 {
            let mut request = prompt();
            match mutation {
                0 => request.model = ModelId::new("openai/other").unwrap(),
                1 => request.messages.push(Message::System {
                    content: "other".into(),
                }),
                2 => request.options.max_output_tokens = Some(20),
                3 => request.tool_choice = ToolChoice::Required,
                4 => request.options.deadline = Some(Duration::ZERO),
                _ => {
                    request.messages = vec![Message::User {
                        content: "different".into(),
                        images: vec![],
                    }]
                }
            }
            assert!(backend.stream_admitted(request, &admission).await.is_err());
        }
        assert_eq!(admission.0.load(Ordering::SeqCst), 0);
        assert_eq!(custody.audit.releases().len(), before);

        let (listener, connector, acceptor) = local_tls_fixture(host).await;
        *grant.transport.lock().unwrap() = Some(ProviderTransport::for_local_tls_fixture(
            uri.clone(),
            listener.local_addr().unwrap(),
            ServerName::try_from(host).unwrap(),
            connector,
            Duration::from_secs(10),
        ));
        let suffix = match turn {
            "complete" => "x".repeat(64 * 1024 - 2),
            "oversize" => "x".repeat(64 * 1024 - 1),
            _ => String::new(),
        };
        let lease = host::lease();
        let interrupted = matches!(turn, "host-withdraw" | "host-interrupt");
        let interrupt = tokio::sync::Notify::new();
        let stopped = tokio::sync::Notify::new();
        let upstream = async {
            let (socket, _) = listener.accept().await.unwrap();
            let mut stream = acceptor.accept(socket).await.unwrap();
            let (headers, body) = read_request(&mut stream, row.body("hello").len()).await;
            row.assert_request(&headers, &body, "hello", custody);
            if interrupted {
                if turn == "host-withdraw" {
                    lease.revoke();
                } else {
                    interrupt.notify_one();
                }
                // Keep TLS open so an upstream disconnect cannot cause the failure.
                stopped.notified().await;
                return;
            }
            let tokens = if suffix.is_empty() { 1 } else { 4096 };
            stream.write_all(&row.reply(&suffix, tokens)).await.unwrap();
            stream.shutdown().await.unwrap();
        };
        if turn == "host" || interrupted {
            let fresh = issue().await.bind_primary(operation(turn).await).unwrap();
            let registration = backend.managed_registration().unwrap().unwrap();
            assert_eq!(registration, fresh.managed_registration().unwrap().unwrap());
            assert_ne!(registration, refused.managed_registration().unwrap().unwrap());
            let deliver = async {
                host::deliver(backend, session.guest.as_deref(), lease.clone(), turn, &interrupt).await;
                stopped.notify_one();
            };
            timeout(Duration::from_secs(20), async { tokio::join!(deliver, upstream) })
                .await
                .unwrap();
            let outcome = evidence().await.assistant_outcome(&id.to_string());
            if interrupted {
                assert_eq!(outcome, None);
                assert!(fresh.recover_completion().await.unwrap().is_none());
                assert!(matches!(
                    fresh.stream_admitted(prompt(), &admission).await,
                    Err(ProviderError::OutcomeUnknown(_))
                ));
            } else {
                assert_eq!(outcome, Some(AssistantOutcome::Completed));
                assert!(matches!(fresh.models().await, Err(ProviderError::Unauthorized(_))));
            }
            let releases = custody.audit.releases();
            assert_eq!(releases.len(), before + 1);
            assert_eq!(
                releases[before].request().correlation_id(),
                &AuditCorrelationId::new(id.to_string()).unwrap()
            );
            continue;
        }
        let (events, ()) = timeout(Duration::from_secs(15), async {
            tokio::join!(backend.stream_admitted(prompt(), &admission), upstream)
        })
        .await
        .unwrap();
        let mut events = events.unwrap();
        if row.streams() || turn != "oversize" {
            let expected = if row.streams() {
                "hi".into()
            } else {
                format!("hi{suffix}")
            };
            assert!(matches!(events.next().await, Some(Ok(StreamEvent::Content(text))) if text == expected));
        }
        assert!(matches!(
            backend.stream_admitted(prompt(), &admission).await,
            Err(ProviderError::OutcomeUnknown(_))
        ));
        assert_eq!(admission.0.load(Ordering::SeqCst), 1);
        let releases = custody.audit.releases();
        assert_eq!(releases.len(), before + 1);
        assert_eq!(
            releases[before].request().correlation_id(),
            &AuditCorrelationId::new(id.to_string()).unwrap()
        );
        if turn == "oversize" {
            assert!(
                matches!(events.next().await, Some(Err(error @ ProviderError::OutcomeUnknown(_))) if !error.is_retryable())
            );
        } else if turn == "withdraw" {
            grant.revoke();
            assert!(matches!(
                events.next().await,
                Some(Err(ProviderError::OutcomeUnknown(_)))
            ));
        } else if turn == "recover" {
            // Access is confirmed and the reply is sealed, but the Session refuses the append.
            set_session_full(session, true).await;
            assert!(matches!(
                events.next().await,
                Some(Err(ProviderError::OutcomeUnknown(_)))
            ));
            set_session_full(session, false).await;
            assert_eq!(evidence().await.assistant_outcome(&id.to_string()), None);
        } else if turn == "restart" {
            // Access cannot be read at all, so the reply is only sealed.
            session.history.set_sealing_admission(TestAdmission::Paused);
            assert!(matches!(
                events.next().await,
                Some(Err(ProviderError::OutcomeUnknown(_)))
            ));
            session.history.set_sealing_admission(TestAdmission::Enabled);
            assert_eq!(evidence().await.assistant_outcome(&id.to_string()), None);
        } else {
            if row.streams() {
                assert!(matches!(events.next().await, Some(Ok(StreamEvent::Content(text))) if text == suffix));
            }
            assert!(
                matches!(events.next().await, Some(Ok(StreamEvent::Finished(done))) if done.content == Some(format!("hi{suffix}")))
            );
        }
        assert!(events.next().await.is_none());
        drop(events);
        if turn == "recover" {
            // A replacement cannot charge again while settlement is unconfirmed.
            let replacement = issue().await;
            assert_eq!(replacement.primary_invocation_id(turn).unwrap(), id);
            let recovered = replacement.bind_primary(operation(turn).await).unwrap();
            let admission = Admission(AtomicUsize::new(0));
            let denials = custody.audit.denials().len();
            assert!(matches!(
                recovered.stream_admitted(prompt(), &admission).await,
                Err(error @ ProviderError::OutcomeUnknown(_)) if !error.is_retryable()
            ));
            assert_eq!(admission.0.load(Ordering::SeqCst), 1);
            assert_eq!(custody.audit.releases().len(), before + 1);
            assert_eq!(custody.audit.denials().len(), denials);
            assert!(bound.reconcile_completion().await.unwrap().is_some());
        }
        let bound = if turn == "restart" {
            // Discard every owner of the pending command before opening the journal again.
            drop(backend);
            drop(bound);
            let history = session.js.get_stream(SESSION_STREAM).await.unwrap();
            let count = history.get_info().await.unwrap().state.messages;
            let withdrawn = issue().await;
            let denied = withdrawn.bind_primary(operation(turn).await).unwrap();
            withdrawn.revoke();
            assert!(matches!(
                denied.recover_completion().await,
                Err(SessionError::AuthorityWithdrawn)
            ));
            let replacement = issue().await;
            assert_eq!(replacement.primary_invocation_id(turn).unwrap(), id);
            let mut wrong = operation(turn).await;
            wrong.outcome_writer = SubjectPrincipal::from_tokens("person", "other").unwrap();
            let denied = replacement.bind_primary(wrong).unwrap();
            assert!(matches!(
                denied.recover_completion().await,
                Err(SessionError::SourceChanged)
            ));
            assert_eq!(history.get_info().await.unwrap().state.messages, count);

            let recovered = Arc::new(replacement.bind_primary(operation(turn).await).unwrap());
            assert!(recovered.reconcile_completion().await.unwrap().is_none());
            let position = recovered.recover_completion().await.unwrap().unwrap();
            assert_eq!(position, evidence().await.position());
            assert!(matches!(
                recovered.recover_completion().await,
                Err(SessionError::SourceChanged)
            ));
            assert_eq!(history.get_info().await.unwrap().state.messages, count + 1);
            recovered
        } else {
            bound
        };
        assert!(bound.reconcile_completion().await.unwrap().is_none());
        let observed = evidence().await.assistant_outcome(&id.to_string());
        if matches!(turn, "withdraw" | "oversize") {
            assert_eq!(observed, None);
        } else {
            assert_eq!(observed, Some(AssistantOutcome::Completed));
            assert!(bound.models().await.is_err());
            assert!(matches!(
                issue().await.primary_invocation_id(turn),
                Err(GrantError::Denied)
            ));
        }
        assert_eq!(custody.audit.releases().len(), before + 1);
    }
    if row.0 != Endpoint::OpenAi {
        turn::check(session, routes, policy, custody).await;
    }
}
