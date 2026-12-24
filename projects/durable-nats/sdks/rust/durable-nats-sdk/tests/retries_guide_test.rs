//! Executable examples for `docs/retries.md`.

use durable_nats_macros::function;
use durable_nats_sdk::context::Context;
use durable_nats_sdk::error::Result;
use durable_nats_sdk::provider::ProviderKey;
use durable_nats_sdk::retry::RetryPolicy;

#[test]
fn retry_policy_example() {
    let policy = RetryPolicy {
        max_attempts: 3,
        base_delay_ms: 100,
        max_delay_ms: 10_000,
        multiplier: 2.0,
        policy_id: None,
    };
    assert_eq!(policy.max_attempts, 3);
}

#[function(allow_nondeterminism)]
async fn record_retry_telemetry(ctx: Context) -> Result<()> {
    let retry_attempt = ctx.retry_attempt();
    tracing::info!(retry_attempt, "application retry telemetry");
    Ok(())
}

#[test]
fn telemetry_example_compiles() {
    let _f: fn(Context, Vec<durable_nats_sdk::wire::Value>) -> _ = record_retry_telemetry;
}

struct Timeout;

fn charge_once(
    key: &ProviderKey,
    charge: impl FnOnce(&str) -> std::result::Result<String, Timeout>,
    lookup: impl FnOnce(&str) -> Option<String>,
) -> Result<String> {
    match charge(key.as_str()) {
        Ok(receipt) => Ok(receipt),
        Err(Timeout) => {
            lookup(key.as_str()).ok_or_else(|| anyhow::anyhow!("charge outcome unknown").into())
        }
    }
}

#[function]
async fn charge(ctx: Context, order_id: String) -> Result<String> {
    let key = ctx.provider_key();
    charge_once(&key, |key| Ok(format!("{order_id}:{key}")), |_key| None)
}

#[test]
fn reconciliation_example_uses_the_stable_key() {
    let _f: fn(Context, Vec<durable_nats_sdk::wire::Value>) -> _ = charge;

    let key = ProviderKey::from_parts("orders", "order-42", "order-42/0");
    let receipt = charge_once(&key, |_| Err(Timeout), |_| Some("receipt-1".to_owned()))
        .expect("existing receipt");
    assert_eq!(receipt, "receipt-1");

    let error = charge_once(&key, |_| Err(Timeout), |_| None).expect_err("unknown outcome");
    assert!(error.to_string().contains("charge outcome unknown"));
}
