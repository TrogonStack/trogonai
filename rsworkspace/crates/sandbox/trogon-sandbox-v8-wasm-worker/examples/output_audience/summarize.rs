use std::error::Error;
use std::fs;
use std::time::Duration;

use rusqlite::Connection;
use tokio_util::sync::CancellationToken;
use trogon_sandbox_contract::{MountAccess, OutputStream, WasiPreopenSpec, WasmCapabilityGrant};
use trogon_sandbox_v8_wasm_worker::{GuestOutcome, run_wasm};
use uuid::Uuid;

use super::store::{self, Audience};

pub(super) async fn record_report(
    db: &Connection,
    component: &[u8],
    amounts: &str,
    audience: Audience,
) -> Result<Uuid, Box<dyn Error>> {
    let input = tempfile::tempdir()?;
    fs::write(input.path().join("amounts.txt"), amounts)?;
    let grant = WasmCapabilityGrant {
        preopens: vec![WasiPreopenSpec::new(
            input.path().to_str().ok_or("input path must be UTF-8")?,
            "/input",
            MountAccess::ReadOnly,
        )?],
        allowed_egress: vec![],
    };
    let outcome = run_wasm(
        component.to_vec(),
        64,
        Duration::from_secs(30),
        CancellationToken::new(),
        Some(grant),
    )
    .await?;
    let output = match outcome {
        GuestOutcome::Completed { output } => output,
        GuestOutcome::Failed { .. } => return Err("report guest failed".into()),
        GuestOutcome::TimedOut { .. } => return Err("report guest timed out".into()),
        GuestOutcome::Cancelled { .. } => return Err("report guest was cancelled".into()),
    };
    let stdout: String = output
        .lines
        .into_iter()
        .filter_map(|(stream, text)| (stream == OutputStream::Stdout).then_some(text))
        .collect();
    Ok(store::record(db, &stdout, audience)?)
}
