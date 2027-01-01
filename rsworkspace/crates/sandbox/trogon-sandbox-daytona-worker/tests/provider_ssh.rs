//! Gateway discovery, scoped credentials and validity for SSH access.

mod support;

use serde_json::json;
use support::{Fake, SANDBOX, TestResult, key};
use trogon_sandbox_contract::{LeaseError, SshAccessResponse};

fn route() -> String {
    format!("/sandboxes/{SANDBOX}/access-token")
}

fn gateway(fake: &Fake, host: &str, port: u16) {
    fake.json(
        "GET",
        &format!("/sandboxes/{SANDBOX}"),
        200,
        json!({"id": SANDBOX, "status": "running", "ssh_gateway_host": host, "ssh_gateway_port": port}),
    );
}

fn grant(token: &str) -> serde_json::Value {
    json!({"access_token": token, "expires_at": "2099-01-01T00:00:00Z",
           "token_type": "Bearer", "operations": ["ssh"], "ports": []})
}

#[tokio::test]
async fn ssh_uses_the_sandbox_gateway_and_an_ssh_only_token_for_the_requested_seconds() -> TestResult {
    let fake = Fake::start().await?;
    gateway(&fake, "gateway.example", 2222);
    let token = key();
    fake.json("POST", &route(), 201, grant(&token));
    let provider = fake.provider()?;

    let response = provider.ssh_access_for_sandbox(SANDBOX, Some(541)).await;

    let SshAccessResponse::Available(access) = response else {
        return Err("expected SSH access".into());
    };
    assert_eq!(access.host, "gateway.example");
    assert_eq!(access.port, 2222);
    assert!(access.user == format!("{SANDBOX}#{token}"));
    assert!(access.command == Some(format!("ssh -p 2222 '{SANDBOX}#{token}@gateway.example'")));
    assert_eq!(access.expires_at, Some(4_070_908_800));
    let calls = fake.calls("POST", &route());
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].json(),
        json!({"operations": ["ssh"], "ports": [], "ttl_seconds": 541})
    );
    Ok(())
}

#[tokio::test]
async fn an_access_without_a_validity_lasts_an_hour() -> TestResult {
    let fake = Fake::start().await?;
    gateway(&fake, "gateway.example", 22);
    fake.json("POST", &route(), 201, grant(&key()));
    let provider = fake.provider()?;

    let response = provider.ssh_access_for_sandbox(SANDBOX, None).await;

    assert!(matches!(response, SshAccessResponse::Available(_)));
    assert_eq!(fake.calls("POST", &route())[0].json()["ttl_seconds"], 3600);
    Ok(())
}

#[tokio::test]
async fn a_validity_under_a_minute_stays_under_a_minute() -> TestResult {
    let fake = Fake::start().await?;
    gateway(&fake, "gateway.example", 22);
    fake.json("POST", &route(), 201, grant(&key()));
    let provider = fake.provider()?;

    provider.ssh_access_for_sandbox(SANDBOX, Some(1)).await;

    assert_eq!(fake.calls("POST", &route())[0].json()["ttl_seconds"], 1);
    Ok(())
}

#[tokio::test]
async fn a_sandbox_daytona_does_not_know_is_denied() -> TestResult {
    let fake = Fake::start().await?;
    let response = fake.provider()?.ssh_access_for_sandbox(SANDBOX, None).await;
    assert!(matches!(
        response,
        SshAccessResponse::Denied(LeaseError::Backend { .. })
    ));
    assert_eq!(fake.count("POST", &route()), 0);
    Ok(())
}

#[tokio::test]
async fn an_unusable_gateway_is_denied_before_minting_access() -> TestResult {
    let fake = Fake::start().await?;
    for (host, port) in [("", 22), ("gateway.example", 0), ("a' b", 22), ("a@b", 22)] {
        gateway(&fake, host, port);
        let response = fake.provider()?.ssh_access_for_sandbox(SANDBOX, None).await;
        assert!(matches!(
            response,
            SshAccessResponse::Denied(LeaseError::Backend { .. })
        ));
    }
    assert_eq!(fake.count("POST", &route()), 0);
    Ok(())
}

#[tokio::test]
async fn a_token_with_a_wrong_scope_or_invalid_expiry_is_never_handed_out() -> TestResult {
    let fake = Fake::start().await?;
    gateway(&fake, "gateway.example", 2222);
    let token = key();
    for (field, invalid) in [
        ("operations", json!(["ssh", "toolbox"])),
        ("ports", json!(null)),
        ("expires_at", json!("soon")),
        ("expires_at", json!("1970-01-01T00:00:00Z")),
        ("token_type", json!("other")),
    ] {
        let mut invalid_grant = grant(&token);
        invalid_grant[field] = invalid;
        fake.json("POST", &route(), 201, invalid_grant);
        let response = fake.provider()?.ssh_access_for_sandbox(SANDBOX, None).await;
        assert!(matches!(
            response,
            SshAccessResponse::Denied(LeaseError::Backend { .. })
        ));
        assert!(!format!("{response:?}").contains(&token));
    }
    Ok(())
}
