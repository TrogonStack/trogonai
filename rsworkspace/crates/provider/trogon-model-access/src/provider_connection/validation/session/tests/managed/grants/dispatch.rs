use axum::http::Uri;
use tokio::io::AsyncWriteExt;
use tokio::time::timeout;
use tokio_rustls::rustls::pki_types::ServerName;
use trogon_credential_domain::AuditCorrelationId;

use self::Scenario::*;
use super::*;
use crate::provider_connection::{
    transport::{ProviderTransport, tests::read_request},
    validation::{constants::OPENAI_RESPONSES_URI, issuer::tests::local_openai_fixture},
};

const EVENT: &[u8] = b"event: response.completed\ndata: {\"type\":\"response.completed\"}\n\n";

enum Scenario {
    Complete,
    WrongContentType,
    Interrupted,
    Withdraw,
    Rotated,
}

pub(super) async fn check_dispatch(
    session: &ManagedSession,
    routes: &Arc<Routes>,
    policy: &Policy,
    model_owner: &watch::Sender<bool>,
    custody: &SessionCustody,
) {
    for (turn, scenario) in [
        ("dispatch", Complete),
        ("wrong-media", WrongContentType),
        ("interrupted", Interrupted),
        ("revoked", Withdraw),
        ("rotated", Rotated),
    ] {
        let grant = routes
            .issue_primary(
                &session.history.runtime,
                &session.history.caller,
                &session.history.key,
                "attempt",
                &session.digest,
                policy,
            )
            .await
            .unwrap();
        let request = PrimaryInvocation {
            id: grant.primary_invocation_id(turn).unwrap(),
            ..invocation()
        };
        let proof = session
            .supervisor
            .prove_primary(grant.ticket(), policy.audience(), &request)
            .await
            .unwrap();
        let (listener, connector, acceptor) = local_openai_fixture().await;
        let transport = ProviderTransport::for_local_tls_fixture(
            Uri::from_static(OPENAI_RESPONSES_URI),
            listener.local_addr().unwrap(),
            ServerName::try_from("api.openai.com").unwrap(),
            connector,
            Duration::from_secs(10),
        );
        let before = custody.audit.releases().len();
        let dispatch = grant.dispatch_using(&request, &proof, custody.client(), async { Ok(transport) });
        if matches!(scenario, Rotated) {
            custody.rotate().await;
            assert!(matches!(dispatch.await, Err(DispatchError::Custody)));
            assert_eq!(custody.audit.releases().len(), before);
            assert_eq!(custody.audit.denials().len(), 1);
            assert!(timeout(Duration::from_millis(100), listener.accept()).await.is_err());
            continue;
        }

        let upstream = async {
            let (socket, _) = listener.accept().await.unwrap();
            let mut stream = acceptor.accept(socket).await.unwrap();
            let (headers, body) = read_request(&mut stream, request.body.len()).await;
            assert!(headers.starts_with(b"POST /v1/responses HTTP/1.1\r\n"));
            assert!(body == request.body);
            let headers = std::str::from_utf8(&headers).unwrap();
            let header = |key: &str| {
                headers.lines().find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case(key).then(|| value.trim())
                })
            };
            assert!(
                header("authorization")
                    .and_then(|value| value.strip_prefix("Bearer "))
                    .is_some_and(|value| custody.matches(value))
            );
            assert!(header("host") == Some("api.openai.com"));
            assert!(header("content-type") == Some("application/json"));
            assert!(header("accept") == Some("text/event-stream"));
            let media = if matches!(scenario, WrongContentType) {
                "application/json"
            } else {
                "text/event-stream; charset=utf-8"
            };
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {media}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                EVENT.len()
            );
            stream.write_all(reply.as_bytes()).await.unwrap();
            if matches!(scenario, Complete) {
                stream.write_all(EVENT).await.unwrap();
            }
            stream
        };
        let (result, upstream) = timeout(Duration::from_secs(15), async { tokio::join!(dispatch, upstream) })
            .await
            .unwrap();
        match scenario {
            Complete => {
                let mut stream = result.unwrap();
                let mut bytes = Vec::new();
                while let Some(chunk) = stream.chunk().await.unwrap() {
                    bytes.extend_from_slice(&chunk);
                }
                assert_eq!(bytes, EVENT);
            }
            WrongContentType => assert!(matches!(result, Err(DispatchError::Response))),
            Interrupted => {
                let mut stream = result.unwrap();
                drop(upstream);
                assert!(matches!(stream.chunk().await, Err(DispatchError::OutcomeUnknown)));
            }
            Withdraw => {
                let mut stream = result.unwrap();
                let withdraw = async {
                    tokio::task::yield_now().await;
                    model_owner.send_replace(false);
                };
                let (chunk, ()) = timeout(Duration::from_secs(2), async { tokio::join!(stream.chunk(), withdraw) })
                    .await
                    .unwrap();
                model_owner.send_replace(true);
                assert!(matches!(chunk, Err(DispatchError::OutcomeUnknown)));
                assert!(matches!(stream.chunk().await, Err(DispatchError::OutcomeUnknown)));
            }
            Rotated => unreachable!(),
        }
        if !matches!(scenario, Withdraw) {
            assert!(matches!(
                grant
                    .dispatch_using(&request, &proof, custody.client(), async {
                        panic!("duplicate reached preflight")
                    })
                    .await,
                Err(DispatchError::Admission(GrantError::Replay))
            ));
        }
        let releases = custody.audit.releases();
        assert_eq!(releases.len(), before + 1);
        let record = &releases[before];
        assert_eq!(record.version(), custody.version);
        let released = record.request();
        assert_eq!(released.credential(), &custody.key);
        assert_eq!(released.runtime_service().as_str(), "model-access");
        assert_eq!(
            released.correlation_id(),
            &AuditCorrelationId::new(request.id.to_string()).unwrap()
        );
        assert_eq!(released.destination().host().as_str(), "api.openai.com");
        assert_eq!(released.destination().port().get(), 443);
    }
}
