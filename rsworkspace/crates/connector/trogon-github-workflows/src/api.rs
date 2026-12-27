use std::fs::File;
use std::io::Read;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, ensure};
use trogon_workflows::activation::ContextRejected;
use ureq::Body;
use ureq::http::{HeaderValue, Request, Response, StatusCode, header};

pub(super) trait Transport {
    fn send(&self, request: Request<Vec<u8>>) -> Result<Response<Body>>;
}

pub struct GitHubApi {
    agent: ureq::Agent,
    token_file: PathBuf,
}

impl GitHubApi {
    pub(super) fn new(token_file: PathBuf) -> Self {
        let agent = ureq::Agent::config_builder()
            .https_only(true)
            .http_status_as_error(false)
            .proxy(None)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(30)))
            .build()
            .new_agent();
        Self { agent, token_file }
    }

    fn authorization(&self) -> Result<HeaderValue> {
        let file = File::open(&self.token_file).context("open GitHub token file")?;
        let metadata = file.metadata()?;
        ensure!(metadata.is_file(), "expected a regular token file");
        #[cfg(unix)]
        {
            ensure!(metadata.permissions().mode() & 0o077 == 0, "token file must be private");
        }
        let mut bytes = Vec::from(b"Bearer ".as_slice());
        let size = file.take(8193).read_to_end(&mut bytes)?;
        ensure!(size <= 8192, "oversized GitHub token file");
        while matches!(bytes.last(), Some(b'\n' | b'\r')) {
            bytes.pop();
        }
        let token = &bytes[7..];
        ensure!(
            !token.is_empty() && token.iter().all(u8::is_ascii_graphic),
            "invalid GitHub token file"
        );
        let mut value = HeaderValue::from_bytes(&bytes).map_err(|_| anyhow!("invalid GitHub token file"))?;
        value.set_sensitive(true);
        Ok(value)
    }
}

impl Transport for GitHubApi {
    fn send(&self, mut request: Request<Vec<u8>>) -> Result<Response<Body>> {
        request
            .headers_mut()
            .insert(header::AUTHORIZATION, self.authorization()?);
        if let Some(timeout) = request.extensions_mut().remove::<Duration>() {
            request = self
                .agent
                .configure_request(request)
                .timeout_global(Some(timeout))
                .build();
        }
        if request.method() == "GET" {
            self.agent.run(request.map(|_| ()))
        } else {
            self.agent.run(request)
        }
        .map_err(|_| anyhow!("GitHub transport failed"))
    }
}

pub(super) fn diff(transport: &impl Transport, repository: &str, base: &str, head: &str) -> Result<String> {
    let request = Request::get(format!(
        "https://api.github.com/repos/{repository}/compare/{base}...{head}"
    ))
    .header(header::ACCEPT, "application/vnd.github.diff")
    .header(header::USER_AGENT, "trogon-github-workflows")
    .body(Vec::new())?;
    let mut response = transport.send(request)?;
    let status = response.status();
    if status != StatusCode::OK {
        let headers = response.headers();
        let rate_limited = headers.contains_key(header::RETRY_AFTER)
            || headers.get("x-ratelimit-remaining").is_some_and(|value| value == "0");
        let reason = match status {
            StatusCode::TOO_MANY_REQUESTS => "rate limited, retry later",
            StatusCode::FORBIDDEN if rate_limited => "rate limited, retry later",
            StatusCode::UNAUTHORIZED => "check token",
            StatusCode::FORBIDDEN => "check repository access and rate limits",
            code if code.is_server_error() => "server error, retry later",
            _ => "unexpected response",
        };
        return Err(anyhow!("GitHub compare HTTP {} ({reason})", status.as_u16()));
    }
    let bytes = response
        .body_mut()
        .with_config()
        .limit(1_048_576)
        .read_to_vec()
        .map_err(|error| match error {
            ureq::Error::BodyExceedsLimit(_) => anyhow::Error::msg(ContextRejected("GitHub diff exceeds 1 MiB")),
            _ => anyhow!("failed to read GitHub diff"),
        })?;
    ensure!(
        bytes.is_empty() || bytes.starts_with(b"diff --git "),
        "unexpected GitHub compare format"
    );
    String::from_utf8(bytes).map_err(|_| anyhow!("expected a UTF-8 GitHub diff"))
}

fn github_json(transport: &impl Transport, request: Request<Vec<u8>>) -> Result<serde_json::Value> {
    let mut response = transport.send(request)?;
    ensure!(
        response.status() == StatusCode::OK,
        "GitHub review HTTP {}",
        response.status().as_u16()
    );
    let body = response
        .body_mut()
        .with_config()
        .limit(1_048_576)
        .read_to_vec()
        .map_err(|_| anyhow!("could not read GitHub review response"))?;
    serde_json::from_slice(&body).map_err(|_| anyhow!("invalid GitHub review response"))
}

pub(super) fn verify_head(
    transport: &impl Transport,
    url: &str,
    repository_id: std::num::NonZeroU64,
    number: std::num::NonZeroU64,
    review: crate::Review<'_>,
) -> Result<()> {
    let request = Request::get(url)
        .header(header::ACCEPT, "application/vnd.github+json")
        .header(header::USER_AGENT, "trogon-github-workflows")
        .body(Vec::new())?;
    let current = github_json(transport, request)?;
    ensure!(
        crate::positive(&current["number"])? == number
            && crate::positive(&current["base"]["repo"]["id"])? == repository_id
            && crate::positive(&current["head"]["repo"]["id"])?
                == crate::positive(&review.event.payload["pull_request"]["head"]["repo"]["id"])?
            && current["state"] == "open"
            && current["draft"] == false
            && crate::commit(&current["head"]["sha"])? == review.head_sha,
        "pull request closed, draft, moved or head changed"
    );
    Ok(())
}

#[derive(serde::Serialize)]
struct Comment<'a> {
    commit_id: &'a str,
    event: &'static str,
    body: &'a str,
}

pub(super) fn post_review(
    transport: &impl Transport,
    url: &str,
    review: crate::Review<'_>,
) -> Result<std::num::NonZeroU64> {
    let request = Request::post(format!("{url}/reviews"))
        .header(header::ACCEPT, "application/vnd.github+json")
        .header(header::USER_AGENT, "trogon-github-workflows")
        .header(header::CONTENT_TYPE, "application/json")
        .body(serde_json::to_vec(&Comment {
            commit_id: review.head_sha,
            event: "COMMENT",
            body: review.draft,
        })?)?;
    let receipt = github_json(transport, request)?;
    ensure!(
        receipt["commit_id"] == review.head_sha && receipt["state"] == "COMMENTED" && receipt["body"] == review.draft,
        "unexpected GitHub review receipt"
    );
    crate::positive(&receipt["id"])
}
