use std::error::Error;
use std::time::Duration;

use clap::Parser;
use clap::error::ContextKind;
use tokio_util::sync::CancellationToken;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_sandbox_credential_broker::{BrokerArgs, BrokerRunError, FenceMode};

const KEY: &str = "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=";

fn parse(extra: &[&str]) -> Result<BrokerArgs, clap::Error> {
    let mut args = vec!["broker", "--kms-key", KEY];
    args.extend_from_slice(extra);
    BrokerArgs::try_parse_from(args)
}

#[test]
fn defaults_keep_an_optional_fence() -> Result<(), Box<dyn Error>> {
    let args = parse(&[])?;
    assert_eq!(args.nats_url, "nats://127.0.0.1:4222");
    assert_eq!(args.fence_mode, FenceMode::Optional);
    assert!(!format!("{args:?}").contains(KEY));
    Ok(())
}

#[test]
fn flags_override_the_defaults() -> Result<(), Box<dyn Error>> {
    let args = parse(&["--nats-url", "nats://example:1", "--fence-mode", "required"])?;
    assert_eq!(args.nats_url, "nats://example:1");
    assert_eq!(args.fence_mode, FenceMode::Required);
    Ok(())
}

#[test]
fn an_invalid_key_or_mode_is_rejected() {
    assert!(BrokerArgs::try_parse_from(["broker", "--kms-key", "short"]).is_err());
    assert!(parse(&["--fence-mode", "strict"]).is_err());
}

#[tokio::test]
async fn connecting_to_a_closed_port_fails() -> Result<(), Box<dyn Error>> {
    let args = parse(&["--nats-url", "nats://127.0.0.1:1"])?;
    let result = tokio::time::timeout(Duration::from_secs(20), args.connect(&CancellationToken::new())).await?;
    assert!(matches!(result, Err(BrokerRunError::Connect(_))));
    Ok(())
}

#[tokio::test]
async fn serving_stops_when_shutdown_completes() -> Result<(), Box<dyn Error>> {
    let server = JetStreamTestServer::start().await;
    let args = parse(&["--nats-url", server.address()])?;
    tokio::time::timeout(Duration::from_secs(20), args.serve(std::future::ready(()))).await??;
    Ok(())
}

#[test]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        error_string_comparison,
        reason = "the property under test is that the rendered message omits the secret"
    )
)]
fn a_rejected_kms_key_is_not_echoed_in_the_error() -> Result<(), Box<dyn Error>> {
    for key in ["near-miss-root-key-not-base64!", "c2hvcnQta2V5LTEyMzQ1Njc4OQ=="] {
        let Err(err) = BrokerArgs::try_parse_from(["broker", "--kms-key", key]) else {
            return Err(format!("malformed key {key:?} was accepted").into());
        };
        assert!(err.get(ContextKind::InvalidValue).is_none());
        assert!(
            err.get(ContextKind::InvalidArg)
                .is_some_and(|arg| arg.to_string().contains("--kms-key")),
            "the rejection names the argument"
        );
        assert!(err.context().all(|(_, value)| !value.to_string().contains(key)));
        let rendered = err.to_string();
        assert!(!rendered.contains(key), "{rendered}");
    }
    Ok(())
}

#[test]
fn workload_grants_need_the_spiffe_id_socket_and_registrations_together() -> Result<(), Box<dyn Error>> {
    let args = parse(&[
        "--spiffe-id",
        "spiffe://trogon.test/credential-broker",
        "--workload-api-socket",
        "unix:///run/spire/agent-sockets/api.sock",
        "--grant-registration",
        "acme/tickets@3,globex/tickets@1",
    ])?;
    let scopes: Vec<_> = args
        .grant_registrations
        .iter()
        .map(|scope| (scope.tenant(), scope.project(), scope.recovery_fence().get()))
        .collect();
    assert_eq!(scopes, [("acme", "tickets", 3), ("globex", "tickets", 1)]);
    assert!(parse(&["--spiffe-id", "spiffe://trogon.test/credential-broker"]).is_err());
    assert!(parse(&["--grant-registration", "acme/tickets@1"]).is_err());
    Ok(())
}

#[test]
fn a_malformed_grant_setting_is_rejected() {
    let with = |socket: &str, scope: &str| {
        parse(&[
            "--spiffe-id",
            "spiffe://trogon.test/credential-broker",
            "--workload-api-socket",
            socket,
            "--grant-registration",
            scope,
        ])
    };
    assert!(with("unix:///run/api.sock", "acme/tickets@1").is_ok());
    assert!(with("tcp://127.0.0.1:1", "acme/tickets@1").is_err());
    for scope in ["acme/tickets", "acme@1", "acme/tickets@0", "/tickets@1", "acme/a/b@1"] {
        assert!(with("unix:///run/api.sock", scope).is_err(), "{scope}");
    }
    assert!(
        parse(&[
            "--spiffe-id",
            "not-a-spiffe-id",
            "--workload-api-socket",
            "unix:///run/api.sock",
            "--grant-registration",
            "acme/tickets@1",
        ])
        .is_err()
    );
}

#[tokio::test]
async fn a_broker_that_signs_grants_refuses_plaintext_nats() -> Result<(), Box<dyn Error>> {
    let server = JetStreamTestServer::start().await;
    let args = parse(&[
        "--nats-url",
        server.address(),
        "--spiffe-id",
        "spiffe://trogon.test/credential-broker",
        "--workload-api-socket",
        "unix:///run/spire/agent-sockets/api.sock",
        "--grant-registration",
        "acme/tickets@1",
    ])?;
    let result = tokio::time::timeout(Duration::from_secs(20), args.connect(&CancellationToken::new())).await?;
    assert!(matches!(result, Err(BrokerRunError::Connect(_))));
    Ok(())
}

#[tokio::test]
async fn one_scope_with_two_recovery_fences_is_refused_before_connecting() -> Result<(), Box<dyn Error>> {
    let args = parse(&[
        "--nats-url",
        "tls://127.0.0.1:1",
        "--spiffe-id",
        "spiffe://trogon.test/credential-broker",
        "--workload-api-socket",
        "unix:///run/spire/agent-sockets/api.sock",
        "--grant-registration",
        "acme/tickets@1,acme/billing@1,acme/tickets@2",
    ])?;
    let result = args.connect(&CancellationToken::new()).await;
    assert!(matches!(
        result,
        Err(BrokerRunError::DuplicateGrantRegistration { tenant, project }) if tenant == "acme" && project == "tickets"
    ));
    Ok(())
}
