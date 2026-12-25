#![cfg(unix)]

#[path = "composed_named_support/diagnostic_support.rs"]
mod diagnostic_support;
use diagnostic_support::*;

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::ensure;
use tokio::io::{AsyncRead, AsyncReadExt};

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[tokio::test]
async fn diagnostic_tails_redact_split_secrets_and_keep_startup_errors() -> anyhow::Result<()> {
    let secret = format!("owned-{}-diagnostic", "value".repeat(10));
    let input = format!("{} {secret} startup_failure\n", "padding ".repeat(254));
    let tail = Arc::new(Mutex::new(String::new()));
    drain_tail(input.as_bytes(), tail.clone(), vec![secret.clone()]).await;
    let observed = locked(&tail);
    ensure!(!observed.contains(&secret), "the secret leaked into the tail");
    ensure!(observed.contains("startup_failure"), "the startup error was dropped");
    ensure!(observed.contains("[redacted]"), "the secret was not marked as redacted");
    ensure!(observed.len() <= DIAGNOSTIC_BYTES, "the tail exceeded its bound");
    Ok(())
}

#[tokio::test]
async fn oversized_diagnostic_lines_are_omitted_without_partial_secret_output() -> anyhow::Result<()> {
    let input = format!("{}\nstartup_failure\n", "sensitive".repeat(DIAGNOSTIC_BYTES));
    let tail = Arc::new(Mutex::new(String::new()));
    drain_tail(input.as_bytes(), tail.clone(), Vec::new()).await;
    let observed = locked(&tail);
    ensure!(
        !observed.contains("sensitive"),
        "part of the oversized line leaked into the tail"
    );
    ensure!(
        observed.contains("oversized diagnostic line omitted"),
        "the oversized line was not marked as omitted"
    );
    ensure!(observed.contains("startup_failure"), "the startup error was dropped");
    Ok(())
}
