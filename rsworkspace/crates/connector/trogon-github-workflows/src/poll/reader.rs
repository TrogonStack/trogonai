use std::cell::Cell;
use std::time::Duration;

use anyhow::{Result, anyhow, bail, ensure};
use serde::de::DeserializeOwned;
use serde_json::Value;
use ureq::http::{Request, StatusCode, header};

use crate::Transport;

pub(super) struct Reader<'a, T> {
    transport: &'a T,
    pub repository: &'a str,
    timeout: Duration,
    remaining: Cell<u64>,
}

impl<'a, T: Transport> Reader<'a, T> {
    pub fn for_poll(transport: &'a T, repository: &'a str, seconds: u64) -> Self {
        Self {
            transport,
            repository,
            timeout: Duration::from_secs(seconds.min(30)),
            remaining: Cell::new(32 * 1024 * 1024),
        }
    }

    pub fn get(&self, path: &str) -> Result<Value> {
        let request = Request::get(format!("https://api.github.com/{path}"))
            .extension(self.timeout)
            .header(header::ACCEPT, "application/vnd.github+json")
            .header(header::USER_AGENT, "trogon-github-workflows")
            .body(Vec::new())?;
        let mut response = self.transport.send(request)?;
        ensure!(
            response.status() == StatusCode::OK,
            "GitHub poll HTTP {}",
            response.status().as_u16()
        );
        let remaining = self.remaining.get();
        let bytes = response
            .body_mut()
            .with_config()
            .limit(remaining.min(8 * 1024 * 1024))
            .read_to_vec()
            .map_err(|_| anyhow!("could not read bounded GitHub poll response"))?;
        self.remaining.set(remaining - bytes.len() as u64);
        serde_json::from_slice(&bytes).map_err(|_| anyhow!("invalid GitHub poll response"))
    }

    pub fn repo(&self, path: &str) -> Result<Value> {
        self.get(&format!("repos/{}/{path}", self.repository))
    }

    pub fn pages<Item: DeserializeOwned>(&self, path: &str, key: Option<&str>) -> Result<Vec<Item>> {
        let mut all = Vec::new();
        for page in 1..=100 {
            let mut value = self.repo(&format!("{path}?per_page=100&page={page}"))?;
            let rows = match key {
                Some(field) => value
                    .get_mut(field)
                    .ok_or_else(|| anyhow!("missing GitHub poll collection"))?
                    .take(),
                None => value,
            };
            let items: Vec<Item> = serde_json::from_value(rows).map_err(|_| anyhow!("invalid GitHub poll page"))?;
            let count = items.len();
            all.extend(items);
            if count < 100 {
                return Ok(all);
            }
        }
        bail!("GitHub poll page limit exceeded")
    }
}
