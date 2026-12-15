use std::sync::atomic::{AtomicUsize, Ordering};

use axum::http::Uri;
use futures_util::StreamExt;
use tokio::{io::AsyncWriteExt, time::timeout};
use tokio_rustls::rustls::pki_types::ServerName;
use trogon_credential_domain::AuditCorrelationId;
use trogonai_harness_contracts::provider::{
    ProviderAdmission, ProviderAdmissionError, ProviderError, ProviderRequest, StreamEvent, ToolChoice,
};
use trogonai_harness_gateway::HostProviderBackend;
use trogonai_harness_types::{Message, ModelId};

use super::*;
use crate::provider_connection::{
    transport::{ProviderTransport, tests::read_request},
    validation::{constants::OPENAI_RESPONSES_URI, issuer::tests::local_openai_fixture},
};

struct Admission(AtomicUsize);

impl ProviderAdmission for Admission {
    fn admit(&self) -> Result<(), ProviderAdmissionError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

struct Refuse;
impl ProviderAdmission for Refuse {
    fn admit(&self) -> Result<(), ProviderAdmissionError> {
        Err(ProviderAdmissionError::Refused("withdrawn".into()))
    }
}

fn prompt() -> ProviderRequest {
    ProviderRequest {
        model: ModelId::new("openai/gpt-4.1-2025-04-14").unwrap(),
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
    let operation = |turn: &str| PrimaryHostOperation {
        turn_id: turn.to_owned(),
        installed_driver: plan::driver(),
        supervisor: session.supervisor.clone(),
        audience: policy.audience.clone(),
        custody: custody.client(),
    };
    let mut wrong = operation("complete");
    wrong.installed_driver.version = Some("2".into());
    assert!(matches!(grant.bind_primary(wrong), Err(GrantError::Denied)));
    let mut wrong = operation("complete");
    wrong.installed_driver.definition_digest.get_or_insert_default().value[0] ^= 1;
    assert!(matches!(grant.bind_primary(wrong), Err(GrantError::Denied)));
    assert!(matches!(
        grant.bind_primary(operation("absent")),
        Err(GrantError::Denied)
    ));

    let refused = grant.bind_primary(operation("complete")).unwrap();
    assert!(matches!(
        refused.stream_admitted(prompt(), &Refuse).await,
        Err(ProviderError::Unauthorized(_))
    ));
    custody.assert_only_validation();

    for withdraw in [false, true] {
        let turn = if withdraw { "withdraw" } else { "complete" };
        let id = grant.primary_invocation_id(turn).unwrap();
        let backend: Arc<dyn HostProviderBackend> = Arc::new(grant.bind_primary(operation(turn)).unwrap());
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

        let (listener, connector, acceptor) = local_openai_fixture().await;
        *grant.transport.lock().unwrap() = Some(ProviderTransport::for_local_tls_fixture(
            Uri::from_static(OPENAI_RESPONSES_URI),
            listener.local_addr().unwrap(),
            ServerName::try_from("api.openai.com").unwrap(),
            connector,
            Duration::from_secs(10),
        ));
        let upstream = async {
            let (socket, _) = listener.accept().await.unwrap();
            let mut stream = acceptor.accept(socket).await.unwrap();
            let expected =
                serde_json::json!({"model":"gpt-4.1-2025-04-14","stream":true,"input":"hello","store":false});
            let (_, body) = read_request(&mut stream, serde_json::to_vec(&expected).unwrap().len()).await;
            assert_eq!(serde_json::from_slice::<serde_json::Value>(&body).unwrap(), expected);
            let wire = concat!(
                "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}\n\n",
                "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"model\":\"gpt-4.1-2025-04-14\"}}\n\n"
            );
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{wire}",
                wire.len()
            );
            stream.write_all(reply.as_bytes()).await.unwrap();
            stream.shutdown().await.unwrap();
        };
        let (events, ()) = timeout(Duration::from_secs(15), async {
            tokio::join!(backend.stream_admitted(prompt(), &admission), upstream)
        })
        .await
        .unwrap();
        let mut events = events.unwrap();
        assert!(matches!(events.next().await, Some(Ok(StreamEvent::Content(text))) if text == "hi"));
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
        if withdraw {
            grant.revoke();
            assert!(matches!(
                events.next().await,
                Some(Err(ProviderError::OutcomeUnknown(_)))
            ));
        } else {
            assert!(
                matches!(events.next().await, Some(Ok(StreamEvent::Finished(done))) if done.content.as_deref()==Some("hi"))
            );
        }
        assert!(events.next().await.is_none());
        if !withdraw {
            // A new backend and a fresh grant have no local record of the completed operation.
            let replacement = issue().await;
            assert_eq!(replacement.primary_invocation_id(turn).unwrap(), id);
            let recovered = replacement.bind_primary(operation(turn)).unwrap();
            let admission = Admission(AtomicUsize::new(0));
            let denials = custody.audit.denials().len();
            assert!(matches!(
                recovered.stream_admitted(prompt(), &admission).await,
                Err(error @ ProviderError::OutcomeUnknown(_)) if !error.is_retryable()
            ));
            assert_eq!(admission.0.load(Ordering::SeqCst), 1);
            assert_eq!(custody.audit.releases().len(), before + 1);
            assert_eq!(custody.audit.denials().len(), denials);
        }
    }
}
