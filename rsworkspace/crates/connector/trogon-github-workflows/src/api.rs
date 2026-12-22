use std::fs::File;
use std::io::Read;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, ensure};
use ureq::Body;
use ureq::http::{HeaderValue, Request, Response, StatusCode, header};

pub(super) trait Transport {
    fn send(&self, request: Request<()>) -> Result<Response<Body>>;
}

pub(super) struct GitHubApi {
    agent: ureq::Agent,
    token_file: PathBuf,
}

impl GitHubApi {
    pub(super) fn new(token_file: PathBuf) -> Self {
        let agent = ureq::Agent::config_builder()
            .https_only(true)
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
    fn send(&self, mut request: Request<()>) -> Result<Response<Body>> {
        request
            .headers_mut()
            .insert(header::AUTHORIZATION, self.authorization()?);
        self.agent
            .run(request)
            .map_err(|_| anyhow!("GitHub compare request failed"))
    }
}

pub(super) fn diff(transport: &impl Transport, repository: &str, base: &str, head: &str) -> Result<String> {
    let request = Request::get(format!(
        "https://api.github.com/repos/{repository}/compare/{base}...{head}"
    ))
    .header(header::ACCEPT, "application/vnd.github.diff")
    .header(header::USER_AGENT, "trogon-github-workflows")
    .body(())?;
    let mut response = transport.send(request)?;
    ensure!(response.status() == StatusCode::OK, "unexpected GitHub compare status");
    let bytes = response
        .body_mut()
        .with_config()
        .limit(1_048_576)
        .read_to_vec()
        .map_err(|_| anyhow!("failed to read GitHub diff within 1 MiB"))?;
    ensure!(
        bytes.is_empty() || bytes.starts_with(b"diff --git "),
        "unexpected GitHub compare format"
    );
    String::from_utf8(bytes).map_err(|_| anyhow!("expected a UTF-8 GitHub diff"))
}
