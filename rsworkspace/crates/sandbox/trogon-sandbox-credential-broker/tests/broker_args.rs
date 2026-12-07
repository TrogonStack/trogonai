use std::error::Error;
use std::time::Duration;

use clap::Parser;
use clap::error::ContextKind;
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
    let result = tokio::time::timeout(Duration::from_secs(20), args.connect()).await?;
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
