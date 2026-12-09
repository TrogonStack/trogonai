//! Reading the request decider and hold settings from the environment, and
//! starting the decider they describe.

use std::time::Duration;

use futures::StreamExt as _;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_sandbox_contract::{Host, HttpMethod, RequestDecideRequest};
use trogon_sandbox_egress_proxy::held_requests::{DEFAULT_MAX_HELD, DEFAULT_MAX_HELD_BYTES};
use trogon_sandbox_egress_proxy::{RequestDecision, RequestFilter, RequestScheme, RequestView};
use trogon_sandbox_protocol::subjects::{egress_held_verdict, egress_request_decide};

use super::*;
use crate::constants::{
    HOLD_TIMEOUT_MS_ENV_VAR, MAX_HELD_BYTES_ENV_VAR, MAX_HELD_ENV_VAR, REQUEST_DECIDER_MAX_IN_FLIGHT_ENV_VAR,
    REQUEST_DECIDER_TIMEOUT_MS_ENV_VAR,
};
use crate::request_decider_config::RequestDeciderConfig;
use trogon_sandbox_egress_proxy::{ActivityLog, HoldLimits};

fn request_decider(extra: &[(&str, &str)]) -> Result<Option<RequestDeciderConfig>, String> {
    let read_file = file_map(&[("/policy.json", r#""allow_all""#)]);
    load_config(decider_env(extra), read_file).map(|config| config.request_decider)
}

#[test]
fn the_request_decider_is_off_unless_a_timeout_is_set() -> TestResult {
    assert_eq!(request_decider(&[])?, None);
    Ok(())
}

#[test]
fn the_request_decider_reads_its_timeout_and_holds_with_defaults() -> TestResult {
    let config = request_decider(&[
        (REQUEST_DECIDER_TIMEOUT_MS_ENV_VAR, "2000"),
        (HOLD_TIMEOUT_MS_ENV_VAR, "30000"),
    ])?
    .ok_or("expected a request decider")?;
    assert_eq!(config.lease_id, LeaseId::new("lease-1"));
    assert_eq!(config.limits.timeout, Duration::from_secs(2));
    assert_eq!(config.limits.max_in_flight, DeciderLimits::default().max_in_flight);
    assert_eq!(
        config.holds,
        Some(HoldLimits::new(
            Duration::from_secs(30),
            DEFAULT_MAX_HELD,
            DEFAULT_MAX_HELD_BYTES
        )?)
    );
    Ok(())
}

#[test]
fn the_request_decider_reads_its_caps() -> TestResult {
    let config = request_decider(&[
        (REQUEST_DECIDER_TIMEOUT_MS_ENV_VAR, "2000"),
        (REQUEST_DECIDER_MAX_IN_FLIGHT_ENV_VAR, "3"),
        (HOLD_TIMEOUT_MS_ENV_VAR, "1000"),
        (MAX_HELD_ENV_VAR, "2"),
        (MAX_HELD_BYTES_ENV_VAR, "0"),
    ])?
    .ok_or("expected a request decider")?;
    assert_eq!(config.limits.max_in_flight, 3);
    assert_eq!(config.holds, Some(HoldLimits::new(Duration::from_secs(1), 2, 0)?));
    Ok(())
}

#[test]
fn unusable_request_decider_settings_stop_the_proxy() {
    for extra in [
        &[(REQUEST_DECIDER_TIMEOUT_MS_ENV_VAR, "0")][..],
        &[(REQUEST_DECIDER_TIMEOUT_MS_ENV_VAR, "soon")],
        &[
            (REQUEST_DECIDER_TIMEOUT_MS_ENV_VAR, "10"),
            (REQUEST_DECIDER_MAX_IN_FLIGHT_ENV_VAR, "0"),
        ],
        &[(HOLD_TIMEOUT_MS_ENV_VAR, "1000")],
        &[
            (REQUEST_DECIDER_TIMEOUT_MS_ENV_VAR, "10"),
            (HOLD_TIMEOUT_MS_ENV_VAR, "999999999"),
        ],
        &[
            (REQUEST_DECIDER_TIMEOUT_MS_ENV_VAR, "10"),
            (HOLD_TIMEOUT_MS_ENV_VAR, "10"),
            (MAX_HELD_ENV_VAR, "0"),
        ],
    ] {
        assert!(request_decider(extra).is_err(), "{extra:?} was accepted");
    }
}

#[test]
fn the_request_decider_needs_the_violation_nats_settings() -> TestResult {
    let get_env = env_map(&[
        (POLICY_FILE_ENV_VAR, "/policy.json"),
        (REQUEST_DECIDER_TIMEOUT_MS_ENV_VAR, "10"),
    ]);
    let err = load_config(get_env, file_map(&[("/policy.json", r#""allow_all""#)]))
        .err()
        .ok_or("expected an error")?;
    assert!(err.contains(VIOLATION_NATS_URL_ENV_VAR), "{err}");
    Ok(())
}

#[tokio::test]
async fn a_started_request_decider_holds_a_request_until_its_verdict_comes() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let config = RequestDeciderConfig {
        lease_id: LeaseId::new("lease-holds"),
        limits: DeciderLimits {
            timeout: Duration::from_secs(5),
            max_in_flight: 4,
        },
        holds: Some(HoldLimits::new(Duration::from_secs(10), 1, 1024)?),
    };
    let activity = Arc::new(ActivityLog::new());

    let mut questions = client.subscribe(egress_request_decide(&config.lease_id)).await?;
    let oracle = client.clone();
    let asked = tokio::spawn(async move {
        let message = questions.next().await.ok_or("no question")?;
        let question: RequestDecideRequest = serde_json::from_slice(&message.payload)?;
        let ticket = question.hold.clone().ok_or("the question offered no hold")?;
        oracle
            .publish(message.reply.ok_or("no reply subject")?, r#"{"verdict":"hold"}"#.into())
            .await?;
        oracle
            .request(
                egress_held_verdict(&question.lease_id, &ticket.id),
                r#"{"verdict":"deny","status":403,"reason":"held and refused"}"#.into(),
            )
            .await?;
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(question)
    });
    client.flush().await?;

    let decider = config.start(client, Arc::clone(&activity)).await?;
    let host = Host::new("uploads.test")?;
    let method = HttpMethod::new("POST")?;
    let decision = decider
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
        .await;
    let RequestDecision::DenyWith(denial) = decision else {
        return Err(format!("expected the held request to be refused, got {decision:?}").into());
    };
    assert_eq!(denial.answer_status(), 403);
    let question = asked.await?.map_err(|err| err.to_string())?;
    assert!(question.activity.is_some(), "the question carried no activity");
    Ok(())
}
