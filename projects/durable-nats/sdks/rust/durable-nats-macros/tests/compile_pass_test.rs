//! Compile-pass tests for the `#[function]` proc-macro.
//!
//! These tests verify that the macro expands correctly and the resulting code
//! compiles. They do NOT run the functions at runtime; they just confirm that
//! the generated types and signatures are valid.

use durable_nats_macros::function;
use durable_nats_sdk::context::{Context, DependencyMap};
use durable_nats_sdk::durable::{ChildIdSequencer, EffectsCache};
use durable_nats_sdk::error::ClientError;
use durable_nats_sdk::local_network::LocalNetwork;
use durable_nats_sdk::network::Transport;
use durable_nats_sdk::wire::Value;
use durable_nats_sdk::worker::Registry;
use std::sync::Arc;

// ─── Test 1: no extra arguments ──────────────────────────────────────────────

/// A function with only a `ctx` argument should expand to a wrapper that
/// ignores `args` and returns an encoded value.
#[function]
async fn no_args_fn(_ctx: Context) -> Result<i32> {
    Ok(42)
}

#[test]
fn no_args_fn_has_correct_signature() {
    // Verify the macro generated a function with the DurableFn signature by
    // taking a function pointer of the correct type.
    let _f: fn(Context, Vec<Value>) -> _ = no_args_fn;
}

// ─── Test 2: two typed arguments ─────────────────────────────────────────────

/// A function with typed arguments should decode them from `args` via codec.
#[function]
async fn add_fn(_ctx: Context, _x: i32, _y: i32) -> Result<i32> {
    Ok(_x + _y)
}

#[test]
fn add_fn_has_correct_signature() {
    let _f: fn(Context, Vec<Value>) -> _ = add_fn;
}

fn test_context() -> Context {
    Context::new(
        "macro-test",
        1,
        0,
        Arc::new(EffectsCache::new()),
        Arc::new(ChildIdSequencer::new()),
        Arc::new(Registry::new()),
        Arc::new(Transport::new(Arc::new(LocalNetwork::new()), "macro-test")),
        Arc::new(DependencyMap::new()),
    )
}

#[tokio::test]
async fn typed_argument_decode_failures_are_results_not_panics() {
    let missing = add_fn(test_context(), Vec::new()).await;
    assert!(matches!(
        missing,
        Err(ClientError::Terminal(message)) if message.contains("missing argument 0")
    ));

    let malformed = add_fn(
        test_context(),
        vec![Value {
            headers: None,
            data: Some("not-base64".to_owned()),
        }],
    )
    .await;
    assert!(matches!(
        malformed,
        Err(ClientError::Terminal(message)) if message.contains("failed to decode argument 0")
    ));
}
