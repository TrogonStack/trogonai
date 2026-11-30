use std::num::NonZeroU16;
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use serde_json::json;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use trogon_sandbox_actor_agent::{self as agent, ActorIdentitySource, AgentState, BindLeaseRequest};
use trogon_sandbox_contract::{LeaseId, ReadFileResponse, RunCommandResponse, WriteFilesResponse};

use super::{GuestControl, credentials::LeaseCredentials};

#[tokio::test]
async fn lease_bound_https_exec_and_binary_files() -> Result<()> {
    let keys = LeaseCredentials::generate()?;
    let dir = tempfile::tempdir()?;
    let mut bytes = Vec::new();
    keys.disk.write_to(&mut bytes)?;
    let config = agent::control_disk_tls(bytes.as_slice())?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = NonZeroU16::new(listener.local_addr()?.port()).context("missing port")?;
    let state = Arc::new(AgentState::new(ActorIdentitySource::default()).with_reserved_ports([port.get()]));
    let cancel = CancellationToken::new();
    let server = tokio::spawn(agent::serve_control_tls(
        listener,
        agent::control_router(state),
        config,
        cancel.clone(),
    ));
    let control = GuestControl::new(port, &keys)?;
    let binding = BindLeaseRequest {
        lease_id: LeaseId::new("control-test"),
        entropy_seed: None,
        env: Default::default(),
        working_dir: Some(dir.path().to_string_lossy().into_owned()),
        exposed_port: None,
    };
    let other = LeaseCredentials::generate()?;
    for identity in [Some(other.client), None] {
        let mut client = reqwest::Client::builder()
            .use_rustls_tls()
            .tls_built_in_root_certs(false)
            .no_proxy()
            .add_root_certificate(keys.root.clone());
        if let Some(id) = identity {
            client = client.identity(id);
        }
        let client = client.build()?;
        for path in [
            agent::BIND_PATH,
            agent::APPLICATION_PORTS_PATH,
            agent::APPLICATION_HTTP_PATH,
        ] {
            ensure!(
                client
                    .post(format!("https://127.0.0.1:{port}{path}"))
                    .json(&binding)
                    .send()
                    .await
                    .is_err(),
                "unauthorized worker reached {path}"
            );
        }
    }
    let trusted = reqwest::Client::builder()
        .use_rustls_tls()
        .tls_built_in_root_certs(false)
        .no_proxy()
        .add_root_certificate(keys.root.clone())
        .identity(keys.client.clone())
        .build()?;
    let refused = trusted
        .post(format!("https://127.0.0.1:{port}{}", agent::BIND_PATH))
        .json(&binding)
        .send()
        .await?;
    assert_eq!(refused.status(), reqwest::StatusCode::UPGRADE_REQUIRED);
    let unknown = trusted.get(format!("https://127.0.0.1:{port}/app")).send().await?;
    assert_eq!(unknown.status(), reqwest::StatusCode::NOT_FOUND);
    control.bind(&binding).await?;
    check_application_preview(&control, &binding.lease_id, port).await?;
    let path = dir.path().join("binary");
    let write =
        serde_json::from_value(json!({"lease_id":"control-test","files":[{"path":path,"content":[0,128,255]}]}))?;
    assert_eq!(control.write_files(&write).await?, WriteFilesResponse::Written);
    let read = serde_json::from_value(json!({"lease_id":"control-test","path":path}))?;
    assert_eq!(
        control.read_file(&read).await?,
        ReadFileResponse::Content {
            data: vec![0, 128, 255]
        }
    );
    let stat = serde_json::from_value(json!({"lease_id":"control-test","op":{"op":"stat","path":"binary"}}))?;
    assert!(matches!(
        control.file_op(&stat).await?,
        trogon_sandbox_contract::FileOpResponse::Stat { .. }
    ));
    let foreign = serde_json::from_value(json!({"lease_id":"other","op":{"op":"stat","path":"binary"}}))?;
    assert!(matches!(
        control.file_op(&foreign).await?,
        trogon_sandbox_contract::FileOpResponse::Denied(_)
    ));
    let command = serde_json::from_value(
        json!({"lease_id":"control-test","command":["/bin/sh","-c","printf out; printf err >&2; exit 7"]}),
    )?;
    let RunCommandResponse::Completed(result) = control.exec(&command).await? else {
        anyhow::bail!("expected command result")
    };
    assert_eq!(result.exit_code, 7);
    assert_eq!(result.stdout, b"out");
    assert_eq!(result.stderr, b"err");
    let expired = serde_json::from_value(json!({"lease_id":"other-lease","path":path}))?;
    assert!(matches!(
        control.read_file(&expired).await?,
        ReadFileResponse::Denied(_)
    ));
    cancel.cancel();
    server.await??;
    Ok(())
}

async fn check_application_preview(control: &GuestControl, lease: &LeaseId, control_port: NonZeroU16) -> Result<()> {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use trogon_sandbox_contract::{GuestPreviewRequest, Port, PreviewHttpResult};
    let app = TcpListener::bind("127.0.0.1:0").await?;
    let port = Port::new(app.local_addr()?.port())?;
    for reserved in [8110, 8111, control_port.get()] {
        ensure!(
            control
                .declare_application_ports(lease, &[Port::new(reserved)?])
                .await
                .is_err()
        );
    }
    control.declare_application_ports(lease, &[port]).await?;
    ensure!(control.declare_application_ports(lease, &[]).await.is_err());
    let mut request = GuestPreviewRequest {
        lease_id: LeaseId::new("other"),
        port,
        method: "POST".into(),
        path_and_query: "/echo?x=1".into(),
        headers: vec![
            ("connection".into(), "x-private".into()),
            ("x-private".into(), "hidden".into()),
            ("host".into(), "example.invalid".into()),
            ("x-app".into(), "one".into()),
        ],
        body: vec![0, 128, 255, 10],
    };
    ensure!(matches!(
        control.preview(&request).await?,
        PreviewHttpResult::PortNotExposed
    ));
    request.lease_id = lease.clone();
    for (method, path) in [
        ("CONNECT", "/"),
        ("TRACE", "/"),
        ("GET", "//example.invalid/"),
        ("POST", "/_sandbox/v1/exec"),
    ] {
        let mut denied = request.clone();
        denied.method = method.into();
        denied.path_and_query = path.into();
        ensure!(matches!(control.preview(&denied).await?, PreviewHttpResult::Denied(_)));
    }
    let mut oversized = request.clone();
    oversized.body.resize(GuestPreviewRequest::MAX_BODY_BYTES + 1, 0);
    ensure!(matches!(
        control.preview(&oversized).await?,
        PreviewHttpResult::TooLarge
    ));
    let fixture = tokio::spawn(async move {
        let (socket, _) = app.accept().await?;
        let mut socket = BufReader::new(socket);
        let mut lines = Vec::new();
        loop {
            let mut line = String::new();
            ensure!(socket.read_line(&mut line).await? > 0);
            if line == "\r\n" {
                break;
            }
            lines.push(line.trim_end().to_ascii_lowercase());
        }
        ensure!(lines[0] == "post /echo?x=1 http/1.1");
        ensure!(lines.contains(&format!("host: 127.0.0.1:{port}")) && lines.contains(&"x-app: one".into()));
        ensure!(
            !lines
                .iter()
                .any(|line| line.contains("x-private") || line.contains("example.invalid"))
        );
        let mut body = [0; 4];
        socket.read_exact(&mut body).await?;
        ensure!(body == [0, 128, 255, 10]);
        socket.get_mut().write_all(b"HTTP/1.1 307 Temporary Redirect\r\nLocation: /elsewhere\r\nContent-Length: 4\r\nConnection: x-private\r\nx-private: hidden\r\n\r\n").await?;
        socket.get_mut().write_all(&body).await?;
        Ok::<(), anyhow::Error>(())
    });
    let result = control.preview(&request).await?;
    tokio::time::timeout(std::time::Duration::from_secs(5), fixture).await???;
    let PreviewHttpResult::Completed(response) = result else {
        anyhow::bail!("missing application response")
    };
    ensure!(response.status == 307 && response.body == request.body);
    ensure!(response.headers == vec![("location".into(), "/elsewhere".into())]);
    Ok(())
}
