use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_sandbox_contract::{
    DecideMethod, DecideRequest, EgressViolationReason, HeldVerdictReply, HoldId, HttpMethod, LeaseId,
    RequestDecideRequest,
};
use trogon_sandbox_contract::{Host, Port};
use trogon_sandbox_egress_proxy::decider::{Decider, DeciderLimits, Judgment, NatsDeciderTransport, PolicyAmender};
use trogon_sandbox_egress_proxy::policy::Decision;
use trogon_sandbox_egress_proxy::{
    HeldRequests, HoldLimits, RequestDecider, RequestDecision, RequestFilter, RequestScheme, RequestView,
};
use trogon_sandbox_protocol::subjects::{egress_decide, egress_held_verdict, egress_request_decide};

struct IgnoreAmendments;

#[async_trait]
impl PolicyAmender for IgnoreAmendments {
    async fn amend(&self, _host: &Host, _port: Port, _decision: Decision) {}
}

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn unique_lease() -> TestResult<LeaseId> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    Ok(LeaseId::new(format!("decide-{nanos}")))
}

async fn decider_over(client: async_nats::Client, lease: &LeaseId, timeout: Duration) -> Decider {
    Decider::new(
        lease.clone(),
        Arc::new(NatsDeciderTransport::new(client)),
        Arc::new(IgnoreAmendments),
        DeciderLimits {
            timeout,
            max_in_flight: 4,
        },
    )
}

#[tokio::test]
async fn a_responder_on_the_decide_subject_allows_and_denies() -> TestResult {
    let lease = unique_lease()?;
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let mut requests = client.subscribe(egress_decide(&lease)).await?;
    let responder = client.clone();
    tokio::spawn(async move {
        while let Some(message) = requests.next().await {
            let Ok(request) = serde_json::from_slice::<DecideRequest>(&message.payload) else {
                continue;
            };
            let verdict = if request.host.to_string() == "yes.test" {
                r#"{"verdict":"allow","scope":"once"}"#
            } else {
                r#"{"verdict":"deny","scope":"once"}"#
            };
            if let Some(reply) = message.reply {
                let _ = responder.publish(reply, verdict.into()).await;
            }
        }
    });
    client.flush().await?;

    let decider = decider_over(client, &lease, Duration::from_secs(5)).await;
    let port = Port::new(443)?;
    let yes = Host::new("yes.test")?;
    let no = Host::new("no.test")?;
    assert_eq!(
        decider.decide(&yes, port, Some(DecideMethod::Connect)).await,
        Judgment::Allow
    );
    assert_eq!(
        decider.decide(&no, port, Some(DecideMethod::Connect)).await,
        Judgment::Deny(EgressViolationReason::DeciderDenied)
    );
    Ok(())
}

#[tokio::test]
async fn no_responder_denies_instead_of_hanging() -> TestResult {
    let lease = unique_lease()?;
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let decider = decider_over(client, &lease, Duration::from_millis(500)).await;
    let judgment = decider.decide(&Host::new("quiet.test")?, Port::new(443)?, None).await;
    assert!(matches!(
        judgment,
        Judgment::Deny(EgressViolationReason::DeciderUnavailable | EgressViolationReason::DeciderTimedOut)
    ));
    Ok(())
}

/// The question a request decider asks about one `POST`.
async fn decide_post(decider: &RequestDecider) -> TestResult<RequestDecision> {
    let host = Host::new("uploads.test")?;
    let method = HttpMethod::new("POST")?;
    Ok(decider
        .decide(&RequestView {
            host: &host,
            port: 443,
            method: &method,
            path: "/",
            query: None,
            sni: None,
            headers: &[],
            body: None,
            scheme: RequestScheme::Https,
            forms: None,
        })
        .await)
}

#[tokio::test]
async fn a_held_request_is_settled_by_a_verdict_sent_on_its_hold_subject() -> TestResult {
    let lease = unique_lease()?;
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let held = Arc::new(HeldRequests::new(lease.clone(), HoldLimits::default()));
    let _verdicts = Arc::clone(&held).serve_nats(client.clone()).await?;

    let mut questions = client.subscribe(egress_request_decide(&lease)).await?;
    let oracle = client.clone();
    let replies = tokio::spawn(async move {
        let mut replies = Vec::new();
        let verdicts: [&[u8]; 2] = [br#"{"verdict":"allow"}"#, b"not a verdict"];
        for verdict in verdicts {
            let Some(message) = questions.next().await else {
                break;
            };
            let Ok(question) = serde_json::from_slice::<RequestDecideRequest>(&message.payload) else {
                break;
            };
            let (Some(reply), Some(ticket)) = (message.reply, question.hold) else {
                break;
            };
            let _ = oracle.publish(reply, r#"{"verdict":"hold"}"#.into()).await;
            let answer = oracle
                .request(egress_held_verdict(&question.lease_id, &ticket.id), verdict.into())
                .await;
            replies.push(
                answer
                    .ok()
                    .and_then(|answer| serde_json::from_slice::<HeldVerdictReply>(&answer.payload).ok()),
            );
        }
        replies
    });
    client.flush().await?;

    let decider = RequestDecider::new(
        lease.clone(),
        Arc::new(NatsDeciderTransport::new(client.clone())),
        DeciderLimits {
            timeout: Duration::from_secs(5),
            max_in_flight: 4,
        },
    )
    .holding(Arc::clone(&held));
    assert_eq!(decide_post(&decider).await?, RequestDecision::Allow);
    let RequestDecision::DenyWith(refused) = decide_post(&decider).await? else {
        return Err("a malformed held verdict let the request through".into());
    };
    assert_eq!(refused.answer_status(), 503);
    assert_eq!(
        replies.await?,
        vec![Some(HeldVerdictReply::Applied), Some(HeldVerdictReply::Malformed)]
    );

    let gone = client
        .request(
            egress_held_verdict(&lease, &HoldId::new("gone")?),
            r#"{"verdict":"allow"}"#.into(),
        )
        .await?;
    assert_eq!(
        serde_json::from_slice::<HeldVerdictReply>(&gone.payload)?,
        HeldVerdictReply::Unknown
    );
    assert_eq!(held.held(), 0);
    Ok(())
}
