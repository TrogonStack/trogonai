use anyhow::Result;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_verification::report::{LiveRequest, Provider, digest, run_live};

#[tokio::test]
async fn live_report_refuses_a_non_disposable_account_before_provisioning() -> Result<()> {
    let server = JetStreamTestServer::start().await;
    let request = LiveRequest {
        schedule_id: "schedule_0198fa2f-6d0a-7b1a-8cf9-f762e73a1c01".into(),
        source_sequence: 2,
        due_at: "2027-01-15T08:00:00Z".into(),
        provider: Provider::WasmCloud,
        image_digest: digest(b"component"),
        registry_port: 5000,
    };
    let result = run_live(server.client().await, "example", &request).await;
    assert!(result.is_err_and(|err| err.to_string().contains("disposable loopback")));
    let js = server.jetstream().await;
    assert!(js.get_stream("REPORT_RUNS").await.is_err());
    assert!(js.get_stream("REPORT_PROVIDER_EVIDENCE").await.is_err());
    Ok(())
}

#[test]
fn local_request_cannot_override_the_guest_or_command() {
    let input = r#"{
        "schedule_id":"abc",
        "source_sequence":2,
        "due_at":"2027-01-15T08:00:00Z",
        "provider":"kubernetes",
        "image_digest":"abc",
        "registry_port":5000,
        "command":["/bin/true"]
    }"#;
    assert!(serde_json::from_str::<LiveRequest>(input).is_err());
}
