use std::collections::BTreeMap;
use std::time::Duration;

use futures::StreamExt as _;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_sandbox_contract::{EnvVarName, LeaseId};

use super::*;
use crate::{RealValue, RuntimeEnvironment, Sentinel};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
    items
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

#[test]
fn a_command_keeps_its_own_value_over_a_runtime_binding() {
    let mut command = BTreeMap::from([("OWN".to_owned(), "explicit".to_owned())]);
    layer_under_command_env(&mut command, pairs(&[("OWN", "sentinel-a"), ("BOUND", "sentinel-b")]));
    assert_eq!(command.get("OWN").map(String::as_str), Some("explicit"));
    assert_eq!(command.get("BOUND").map(String::as_str), Some("sentinel-b"));
}

#[test]
fn a_runtime_binding_replaces_the_value_from_lease_start() {
    let mut lease = pairs(&[("PATH", "/bin"), ("API_TOKEN", "from-lease-start")]);
    layer_over_lease_env(&mut lease, pairs(&[("API_TOKEN", "sentinel")]));
    assert_eq!(lease, pairs(&[("PATH", "/bin"), ("API_TOKEN", "sentinel")]));
}

#[tokio::test]
async fn the_source_returns_what_the_proxy_answers_and_nothing_when_nobody_does() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let lease = LeaseId::new("lease-1");
    let source = NatsRuntimeEnvironment::new(client.clone()).with_timeout(Duration::from_secs(5));

    // No responder: an empty environment, not an error.
    assert!(source.current(&lease).await.is_empty());

    let sentinel = Sentinel::mint(&RealValue::new("sk-live-super-secret-value-0123456789".to_owned()));
    let payload = RuntimeEnvironment::new([(EnvVarName::new("OPENAI_API_KEY")?, &sentinel)]).encode();
    let mut requests = client
        .subscribe(crate::subjects::egress_runtime_environment(&lease))
        .await?;
    trogon_nats::test_support::confirm_subscribed(&client).await?;
    let responder_client = client.clone();
    let responder = tokio::spawn(async move {
        while let Some(message) = requests.next().await {
            if let Some(reply) = message.reply {
                let _ = responder_client.publish(reply, payload.clone().into()).await;
            }
        }
    });
    assert_eq!(
        source.current(&lease).await,
        vec![("OPENAI_API_KEY".to_owned(), sentinel.as_str().to_owned())]
    );
    responder.abort();
    Ok(())
}

#[tokio::test]
async fn a_payload_that_is_not_sentinel_shaped_yields_nothing() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let lease = LeaseId::new("lease-2");
    let mut requests = client
        .subscribe(crate::subjects::egress_runtime_environment(&lease))
        .await?;
    trogon_nats::test_support::confirm_subscribed(&client).await?;
    let responder_client = client.clone();
    let responder = tokio::spawn(async move {
        while let Some(message) = requests.next().await {
            if let Some(reply) = message.reply {
                let _ = responder_client
                    .publish(
                        reply,
                        br#"{"env":[["TOKEN","sk-live-real-looking-value"]]}"#.to_vec().into(),
                    )
                    .await;
            }
        }
    });
    let source = NatsRuntimeEnvironment::new(client).with_timeout(Duration::from_secs(5));
    assert!(source.current(&lease).await.is_empty());
    responder.abort();
    Ok(())
}
