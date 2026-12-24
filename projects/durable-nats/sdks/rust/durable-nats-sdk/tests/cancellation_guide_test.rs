//! Executable checks for the cancellation guide in README.md.

use durable_nats_sdk::cancellation::{
    CancelEffect, CancelOptions, EffectCertainty, ReconcileOptions, ReconcileOutcome,
};
use durable_nats_sdk::context::Context;
use durable_nats_sdk::error::Result;
use durable_nats_sdk::wire::Value;
use durable_nats_sdk::Client;

async fn cancel_example(client: &Client, run_id: &str) -> Result<()> {
    let canceled = client
        .cancellations()
        .cancel(
            run_id,
            CancelOptions::new("operator")
                .detail("stop this run")
                .requester("operator"),
        )
        .await?;
    assert!(canceled.created);
    let retained = client.cancellations().get(run_id).await?;
    assert_eq!(
        retained.cancellation.cancel_id,
        canceled.cancellation.cancel_id
    );
    let reconciled = client
        .cancellations()
        .reconcile(
            run_id,
            ReconcileOptions::new(ReconcileOutcome::NoEffect, "provider has no charge"),
        )
        .await?;
    assert_eq!(
        reconciled.cancellation.effect.certainty,
        EffectCertainty::None
    );
    Ok(())
}

async fn handler(ctx: Context) -> Result<Value> {
    ctx.on_cleanup(|| async {
        Ok::<_, String>(CancelEffect::new(
            EffectCertainty::Completed,
            "provider receipt 7",
        ))
    })?;
    let _signal = ctx.cancellation();
    if ctx.is_canceled() {
        ctx.now().await?;
    }
    Ok(Value::default())
}

#[test]
fn cancellation_guide_examples_compile() {
    let _ = cancel_example;
    let _ = handler;
}

#[test]
fn cancellation_guide_rules_name_existing_tests() {
    let guide = include_str!("../README.md");
    let start = guide
        .find("## Durable run cancellation")
        .expect("cancellation guide");
    let end = guide[start..]
        .find("## Companion crate")
        .expect("companion section")
        + start;
    let section = &guide[start..end];

    for required in [
        "The reason envelope version is always `1`.",
        "A canceled promise",
        "does not prove that an external effect did not happen.",
        "`Context::on_cleanup`",
        "`ClientConfig::cleanup_timeout`",
        "`workflow:parent`",
        "`workflow:scope = global`",
    ] {
        assert!(section.contains(required), "missing guide rule: {required}");
    }

    let sources = [
        include_str!("cancellation_live_test.rs"),
        include_str!("error_decisions_test.rs"),
        include_str!("../src/cancellation.rs"),
    ];
    let mut rows = 0;
    for line in section.lines() {
        if !line.starts_with("| ") || line.starts_with("| Rule") || line.starts_with("|---") {
            continue;
        }
        rows += 1;
        let columns: Vec<&str> = line.split('|').map(str::trim).collect();
        assert_eq!(columns.len(), 4, "malformed rule row: {line}");
        assert!(!columns[1].is_empty(), "rule without a statement: {line}");
        let names: Vec<&str> = columns[2].split('`').skip(1).step_by(2).collect();
        assert!(!names.is_empty(), "rule without a test: {line}");
        for name in names {
            assert!(
                sources
                    .iter()
                    .any(|source| source.contains(&format!("fn {name}("))),
                "guide names missing test {name}"
            );
        }
    }
    assert!(rows >= 15, "missing cancellation rule rows");
}
