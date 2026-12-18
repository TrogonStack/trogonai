//! The local operator supplies the expected release, never a URL or component from a request.
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use reqwest::{Client, StatusCode, redirect::Policy};
use serde::{Deserialize, Serialize};
use trogon_scheduler::command_host::RoutedDecider;

use super::constants::IO_TIMEOUT;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Configuration {
    port: u16,
    root: PathBuf,
    pin: Pin,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Pin {
    project: String,
    incarnation: String,
    position: u64,
    generation: u64,
    artifact: String,
    deployment: String,
    expires_at: u64,
}

pub(super) struct Guard {
    client: Client,
    origin: String,
    pin: Pin,
}

fn read_file(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let meta = path.symlink_metadata()?;
    ensure!(meta.is_file() && meta.len() <= limit, "invalid route file");
    let bytes = fs::read(path)?;
    ensure!(bytes.len() as u64 <= limit, "oversize route file");
    Ok(bytes)
}

fn digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(super) async fn load(path: &Path) -> Result<(RoutedDecider, Arc<Guard>)> {
    let Configuration { port, root, pin } = serde_json::from_slice(&read_file(path, 8192)?)?;
    ensure!(
        port != 0
            && root.is_absolute()
            && digest(&pin.artifact)
            && digest(&pin.deployment)
            && !pin.project.is_empty()
            && !pin.project.starts_with("rehearsal-")
            && !pin.incarnation.is_empty()
            && pin.position > 0
            && pin.generation > 0,
        "invalid release pin"
    );
    let component = root.join("scheduler").join(format!("{}.wasm", pin.artifact));
    let guard = Arc::new(Guard {
        client: Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .timeout(IO_TIMEOUT)
            .build()?,
        origin: format!("http://127.0.0.1:{port}"),
        pin,
    });
    guard.check().await?;
    let authority = guard.clone();
    let route = tokio::task::spawn_blocking(move || {
        let bytes = read_file(&component, 64 * 1024 * 1024)?;
        let digest = authority.pin.artifact.clone();
        RoutedDecider::load(&bytes, &digest, move || {
            let guard = authority.clone();
            async move { guard.check().await.is_ok() }
        })
        .context("load reviewed Scheduler component")
    })
    .await??;
    guard.check().await?;
    Ok((route, guard))
}

impl Guard {
    pub(super) async fn check(&self) -> Result<()> {
        let response = self
            .client
            .post(format!("{}/api/scheduler/route", self.origin))
            .header("Origin", &self.origin)
            .header("X-Verification-Action", "review")
            .json(&self.pin)
            .send()
            .await?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs();
        ensure!(
            response.status() == StatusCode::NO_CONTENT && now < self.pin.expires_at,
            "Scheduler route unavailable"
        );
        Ok(())
    }
}

pub(super) async fn monitor(guard: Option<Arc<Guard>>) -> Result<()> {
    let Some(guard) = guard else {
        return std::future::pending().await;
    };
    loop {
        guard.check().await?;
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}
