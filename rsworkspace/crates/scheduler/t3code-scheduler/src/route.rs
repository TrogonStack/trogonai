//! The local operator supplies the expected release, never a URL or component from a request.
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail, ensure};
use reqwest::{Client, StatusCode, redirect::Policy};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, Notify};
use trogon_scheduler::command_host::RoutedDecider;

use super::constants::IO_TIMEOUT;

#[cfg(test)]
mod tests;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Configuration {
    port: u16,
    root: PathBuf,
    pin: Pin,
}

#[derive(Deserialize, Serialize, PartialEq)]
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
    path: PathBuf,
    current: Mutex<Option<Configuration>>,
    revoked: Notify,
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

impl Configuration {
    fn read(path: &Path) -> Result<Self> {
        let config: Self = serde_json::from_slice(&read_file(path, 8192)?)?;
        let pin = &config.pin;
        ensure!(
            config.port != 0
                && config.root.is_absolute()
                && digest(&pin.artifact)
                && digest(&pin.deployment)
                && !pin.project.is_empty()
                && !pin.project.starts_with("rehearsal-")
                && !pin.incarnation.is_empty()
                && pin.position > 0
                && pin.generation > 0,
            "invalid release pin"
        );
        Ok(config)
    }

    fn renewal(&self, path: &Path) -> Result<Self> {
        let mut next = Self::read(path)?;
        let expiry = std::mem::replace(&mut next.pin.expires_at, self.pin.expires_at);
        ensure!(
            next.port == self.port && next.root.as_os_str() == self.root.as_os_str() && next.pin == self.pin,
            "Scheduler deployment changed, restart required"
        );
        ensure!(expiry >= self.pin.expires_at, "Scheduler route expiry rolled back");
        next.pin.expires_at = expiry;
        Ok(next)
    }

    fn remaining(&self) -> Result<Duration> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?;
        Duration::from_secs(self.pin.expires_at)
            .checked_sub(now)
            .filter(|duration| !duration.is_zero())
            .context("Scheduler route expired")
    }
}

pub(super) async fn load(path: &Path) -> Result<(RoutedDecider, Arc<Guard>)> {
    let config = Configuration::read(path)?;
    let digest = config.pin.artifact.clone();
    let component = config.root.join("scheduler").join(format!("{digest}.wasm"));
    let guard = Arc::new(Guard::new(path, config)?);
    guard.check().await?;
    let authority = guard.clone();
    let route = tokio::task::spawn_blocking(move || {
        let bytes = read_file(&component, 64 * 1024 * 1024)?;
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
    fn new(path: &Path, config: Configuration) -> Result<Self> {
        Ok(Self {
            client: Client::builder()
                .no_proxy()
                .redirect(Policy::none())
                .timeout(IO_TIMEOUT)
                .build()?,
            origin: format!("http://127.0.0.1:{}", config.port),
            path: path.to_owned(),
            current: Mutex::new(Some(config)),
            revoked: Notify::new(),
        })
    }

    // Serialize the file read, sidecar decision and expiry update across command,
    // execution and monitoring checks. A failed check fences all later requests.
    pub(super) async fn check(&self) -> Result<Duration> {
        let mut current = self.current.lock().await;
        let previous = current.as_ref().context("Scheduler route revoked")?;
        match self.authorize(previous).await {
            Ok((next, remaining)) => {
                *current = Some(next);
                Ok(remaining)
            }
            Err(error) => {
                *current = None;
                self.revoked.notify_one();
                Err(error)
            }
        }
    }

    async fn authorize(&self, previous: &Configuration) -> Result<(Configuration, Duration)> {
        let mut candidate = previous.renewal(&self.path)?;
        // If a renewal lands during the request, ask once more for the new expiry.
        for _ in 0..2 {
            let response = self
                .client
                .post(format!("{}/api/scheduler/route", self.origin))
                .header("Origin", &self.origin)
                .header("X-Verification-Action", "review")
                .json(&candidate.pin)
                .timeout(previous.remaining()?.min(IO_TIMEOUT))
                .send()
                .await?;
            ensure!(
                response.status() == StatusCode::NO_CONTENT,
                "Scheduler route unavailable"
            );
            let latest = candidate.renewal(&self.path)?;
            previous.remaining()?;
            if latest.pin.expires_at == candidate.pin.expires_at {
                let remaining = latest.remaining()?;
                return Ok((latest, remaining));
            }
            candidate = latest;
        }
        bail!("Scheduler route changed during authorization")
    }
}

pub(super) async fn monitor(guard: Option<Arc<Guard>>) -> Result<()> {
    let Some(guard) = guard else {
        return std::future::pending().await;
    };
    loop {
        let remaining = guard.check().await?;
        tokio::select! {
            () = guard.revoked.notified() => bail!("Scheduler route revoked"),
            () = tokio::time::sleep(Duration::from_secs(2).min(remaining)) => {}
        }
    }
}
