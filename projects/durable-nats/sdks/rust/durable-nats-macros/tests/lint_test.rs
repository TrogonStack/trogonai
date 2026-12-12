#![deny(deprecated)]

use durable_nats_macros::function;
use durable_nats_sdk::context::Context;
use durable_nats_sdk::wire::Value;

#[function(allow_nondeterminism)]
async fn opted_out(_ctx: Context) -> durable_nats_sdk::error::Result<u64> {
    let elapsed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default();
    Ok(elapsed)
}

#[function]
async fn recorded(ctx: Context) -> durable_nats_sdk::error::Result<i64> {
    let now = ctx.now().await?;
    Ok(now.as_i64())
}

#[test]
fn opted_out_function_compiles_with_deprecation_denied() {
    let _f: fn(Context, Vec<Value>) -> _ = opted_out;
}

#[test]
fn function_using_ctx_helpers_compiles_with_deprecation_denied() {
    let _f: fn(Context, Vec<Value>) -> _ = recorded;
}
