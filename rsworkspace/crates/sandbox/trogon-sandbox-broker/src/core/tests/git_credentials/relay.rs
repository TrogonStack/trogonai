#![cfg(unix)]

use std::io::Write as _;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::State;
use axum::http::{Request, StatusCode, header};
use axum::response::{IntoResponse as _, Response};
use tokio::net::{TcpListener, UnixListener, UnixStream};
use tokio::task::{JoinHandle, JoinSet};
use trogon_std::env::{ReadEnv, SystemEnv};

use crate::git_http_relay::{GitHttpAuthentication, GitHttpRelay};

use super::*;

struct Origin {
    directory: PathBuf,
    requests: AtomicUsize,
    redirect: AtomicBool,
}

fn fixture_git(directory: &Path) -> Command {
    let mut git = Command::new("git");
    git.current_dir(directory)
        .env_clear()
        .envs(SystemEnv.var_os("PATH").map(|path| ("PATH", path)))
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Synthetic Git Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
        .env("GIT_COMMITTER_NAME", "Synthetic Git Fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid");
    git
}

async fn git(directory: &Path, args: Vec<String>) -> anyhow::Result<bool> {
    let directory = directory.to_owned();
    Ok(tokio::task::spawn_blocking(move || {
        fixture_git(&directory)
            .args(args)
            .output()
            .map(|out| out.status.success())
    })
    .await??)
}

async fn fixture_origin(State(origin): State<Arc<Origin>>, request: Request<Body>) -> Response {
    origin.requests.fetch_add(1, Ordering::SeqCst);
    let expected_authorization = format!("Bearer {FIXTURE_TOKEN}");
    if request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        != Some(expected_authorization.as_str())
        || !request.uri().path().starts_with("/team/project.git/")
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    if origin.redirect.load(Ordering::SeqCst) {
        return (
            StatusCode::TEMPORARY_REDIRECT,
            [(header::LOCATION, "/other.git/info/refs")],
        )
            .into_response();
    }
    let (head, body) = request.into_parts();
    let Ok(body) = to_bytes(body, 1024 * 1024).await else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let backend = tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<u8>> {
        let mut command = fixture_git(&origin.directory);
        command
            .arg("http-backend")
            .env("GIT_PROJECT_ROOT", &origin.directory)
            .env("GIT_HTTP_EXPORT_ALL", "1")
            .env("REQUEST_METHOD", head.method.as_str())
            .env("PATH_INFO", head.uri.path())
            .env("QUERY_STRING", head.uri.query().unwrap_or_default())
            .env("REMOTE_USER", "synthetic")
            .env("CONTENT_LENGTH", body.len().to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Some(value) = head.headers.get(header::CONTENT_TYPE) {
            command.env("CONTENT_TYPE", value.to_str()?);
        }
        if let Some(value) = head.headers.get("git-protocol") {
            command.env("HTTP_GIT_PROTOCOL", value.to_str()?);
        }
        let mut child = command.spawn()?;
        child
            .stdin
            .take()
            .ok_or_else(|| anyhow::anyhow!("missing fixture stdin"))?
            .write_all(&body)?;
        let output = child.wait_with_output()?;
        anyhow::ensure!(output.status.success(), "fixture git HTTP backend failed");
        Ok(output.stdout)
    })
    .await;
    let Ok(Ok(output)) = backend else {
        return StatusCode::BAD_GATEWAY.into_response();
    };
    let Some(split) = output.windows(4).position(|bytes| bytes == b"\r\n\r\n") else {
        return StatusCode::BAD_GATEWAY.into_response();
    };
    let headers = String::from_utf8_lossy(&output[..split]);
    let Some(content_type) = headers.lines().find_map(|line| line.strip_prefix("Content-Type: ")) else {
        return StatusCode::BAD_GATEWAY.into_response();
    };
    (
        [(header::CONTENT_TYPE, content_type.to_owned())],
        output[split + 4..].to_vec(),
    )
        .into_response()
}

async fn serve(router: Router) -> anyhow::Result<(SocketAddr, JoinHandle<std::io::Result<()>>)> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let address = listener.local_addr()?;
    let task = tokio::spawn(async move { axum::serve(listener, router).await });
    Ok((address, task))
}

async fn relay(
    fixture: &GitCredentialFixture,
    address: SocketAddr,
    socket_path: PathBuf,
) -> anyhow::Result<(SocketAddr, [JoinHandle<std::io::Result<()>>; 2])> {
    let router = GitHttpRelay::new(
        fixture.core.clone(),
        fixture.credentials.clone(),
        fixture.binding.clone(),
        fixture.request.clone(),
        GitHttpAuthentication::Bearer,
    )?
    .use_fixture_origin(address)?
    .router();
    let host = UnixListener::bind(&socket_path)?;
    let guest = TcpListener::bind(("127.0.0.1", 0)).await?;
    let guest_address = guest.local_addr()?;
    let host_task = tokio::spawn(async move { axum::serve(host, router).await });
    let guest_task = tokio::spawn(async move {
        let mut forwards = JoinSet::new();
        loop {
            tokio::select! {
                accepted = guest.accept() => {
                    let (mut client, _) = accepted?;
                    let socket_path = socket_path.clone();
                    forwards.spawn(async move {
                        let mut host = UnixStream::connect(&socket_path).await?;
                        tokio::io::copy_bidirectional(&mut client, &mut host).await
                    });
                }
                _ = forwards.join_next(), if !forwards.is_empty() => {}
            }
        }
    });
    Ok((guest_address, [host_task, guest_task]))
}

#[tokio::test]
async fn real_git_fetch_and_push_are_fenced_at_the_local_synthetic_origin() -> TestResult {
    let temp = tempfile::tempdir()?;
    let upstream = temp.path().join("origin");
    let repo = upstream.join("team/project.git");
    let local = temp.path().join("local");
    let fetched = temp.path().join("fetched");
    std::fs::create_dir_all(&repo)?;
    std::fs::create_dir(&local)?;
    std::fs::create_dir(&fetched)?;
    let args = |arguments: &[&str]| arguments.iter().map(ToString::to_string).collect();
    assert!(git(&repo, args(&["init", "--bare", "-b", "main"])).await?);
    assert!(git(&repo, args(&["config", "http.receivepack", "true"])).await?);
    assert!(git(&local, args(&["init", "-b", "main"])).await?);
    assert!(git(&local, args(&["commit", "-m", "Synthetic fixture", "--allow-empty"])).await?);
    assert!(
        git(
            &local,
            vec![
                "push".to_string(),
                repo.display().to_string(),
                "HEAD:refs/heads/main".to_string()
            ]
        )
        .await?
    );
    assert!(git(&fetched, args(&["init", "-b", "main"])).await?);
    let origin = Arc::new(Origin {
        directory: upstream,
        requests: AtomicUsize::new(0),
        redirect: AtomicBool::new(false),
    });
    let (origin_address, origin_task) =
        serve(Router::new().fallback(fixture_origin).with_state(origin.clone())).await?;

    let fetch = git_credential_fixture(GitCredentialOperation::Fetch).await?;
    let (fetch_address, fetch_tasks) = relay(&fetch, origin_address, temp.path().join("fetch.sock")).await?;
    let fetch_url = format!("http://{fetch_address}/repository.git");
    assert!(git(&fetched, args(&["fetch", &fetch_url, "refs/heads/main"])).await?);
    assert!(git(&fetched, args(&["rev-parse", "--verify", "FETCH_HEAD"])).await?);
    let authorized_requests = origin.requests.load(Ordering::SeqCst);
    assert!(!git(&local, args(&["push", &fetch_url, "HEAD:refs/heads/denied"])).await?);
    assert_eq!(origin.requests.load(Ordering::SeqCst), authorized_requests);

    let push = git_credential_fixture(GitCredentialOperation::Push).await?;
    let (push_address, push_tasks) = relay(&push, origin_address, temp.path().join("push.sock")).await?;
    let push_url = format!("http://{push_address}/repository.git");
    assert!(git(&local, args(&["push", &push_url, "HEAD:refs/heads/synthetic"])).await?);
    assert!(git(&repo, args(&["show-ref", "--verify", "refs/heads/synthetic"])).await?);
    assert!(!git(&repo, args(&["show-ref", "--verify", "refs/heads/denied"])).await?);

    let discovery = format!("{fetch_url}/info/refs?service=git-upload-pack");
    origin.redirect.store(true, Ordering::SeqCst);
    let before_redirect = origin.requests.load(Ordering::SeqCst);
    let client = reqwest::Client::builder().no_proxy().build()?;
    let response = client.get(&discovery).send().await?;
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    assert!(!response.headers().contains_key(header::LOCATION));
    assert_eq!(origin.requests.load(Ordering::SeqCst), before_redirect + 1);
    origin.redirect.store(false, Ordering::SeqCst);

    let active_requests = origin.requests.load(Ordering::SeqCst);
    let mut stopped = fetch.record.clone();
    stopped.status = LeaseStatus::Cancelling;
    fetch.core.active_leases.put(&stopped).await?;
    let response = client.get(discovery).send().await?;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(origin.requests.load(Ordering::SeqCst), active_requests);
    for task in fetch_tasks.into_iter().chain(push_tasks).chain([origin_task]) {
        task.abort();
        let _ = task.await;
    }
    Ok(())
}
