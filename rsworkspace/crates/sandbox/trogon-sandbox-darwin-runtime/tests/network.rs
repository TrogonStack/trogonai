use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::PathBuf;
use std::time::Duration;
use trogon_sandbox_contract::{GuestPreviewRequest, LeaseId, Port, PreviewHttpResult};
use trogon_std::env::{ReadEnv as _, SystemEnv};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use trogon_sandbox_contract::{CommandOutput, GuestExecutionMode, RunCommandResponse};
use trogon_sandbox_darwin_runtime::{DarwinLease, DarwinRuntime};

struct NetworkFixture {
    lease: DarwinLease,
    name: &'static str,
    address: Ipv4Addr,
    gateway: Ipv4Addr,
    _state: tempfile::TempDir,
}

impl NetworkFixture {
    async fn launch(var: &str, name: &'static str, ports: &[u16]) -> Result<Self> {
        let path = PathBuf::from(SystemEnv.var_os(var).with_context(|| format!("set {var}"))?);
        let manifest: Value = serde_json::from_reader(std::fs::File::open(&path)?)?;
        let state = tempfile::tempdir()?;
        let runtime = DarwinRuntime::from_manifest(&path, state.path()).await?;
        ensure!(
            runtime.guest().execution_mode == GuestExecutionMode::Native,
            "wrong fixture for {var}"
        );
        runtime.recover().await?;
        let address = Ipv4Addr::new(192, 0, 2, 2);
        let gateway = Ipv4Addr::new(192, 0, 2, 1);
        let payload = serde_json::from_value(json!({
            "lease_id": name, "request": {"tenant": name, "provider_pref":["darwin_vm"], "ttl_seconds":600,
            "idempotency_key":name, "persistent":false, "spec":{"image":{"kind":"registry","reference":manifest["image"]},
            "workspace":{"empty":{}}, "platform":{"guest":runtime.guest()}, "cpu_seconds":120, "exposed_ports":ports,
            "memory_mib":manifest["max_memory_mib"], "network_policy":"deny_all", "working_dir":"/tmp"}}
        }))?;
        let lease = runtime.launch(&payload).await?;
        Ok(Self {
            lease,
            name,
            address,
            gateway,
            _state: state,
        })
    }

    async fn start_listener(&self, address: Ipv4Addr, port: u16, executable: &[u8]) -> Result<()> {
        let path = "/tmp/trogon-network-listener";
        let upload =
            serde_json::from_value(json!({"lease_id":self.name,"files":[{"path":path,"content":executable}]}))?;
        ensure!(matches!(
            self.lease.control().write_files(&upload).await?,
            trogon_sandbox_contract::WriteFilesResponse::Written
        ));
        let chmod = serde_json::from_value(
            json!({"lease_id":self.name,"cwd":"/tmp","command":["/bin/chmod","700",path],"timeout_seconds":15}),
        )?;
        ensure!(
            matches!(self.lease.control().exec(&chmod).await?, RunCommandResponse::Completed(output) if output.exit_code == 0)
        );
        let command = [
            "/bin/sh",
            "-c",
            "exec \"$@\" >/tmp/net-proof.log 2>&1",
            "serve",
            path,
            &address.to_string(),
            &port.to_string(),
            self.name,
        ];
        let request = serde_json::from_value(
            json!({"lease_id":self.name,"command":command,"cwd":"/tmp","detached":true,"timeout_seconds":300}),
        )?;
        ensure!(
            matches!(
                self.lease.control().exec(&request).await?,
                RunCommandResponse::Started(_)
            ),
            "{} listener did not start",
            self.name
        );
        let log = serde_json::from_value(json!({"lease_id":self.name,"path":"/tmp/net-proof.log"}))?;
        for _ in 0..10 {
            if let trogon_sandbox_contract::ReadFileResponse::Content { data } =
                self.lease.control().read_file(&log).await?
            {
                if data == b"ready\n" {
                    return Ok(());
                }
                ensure!(
                    data.is_empty(),
                    "{} listener: {}",
                    self.name,
                    String::from_utf8_lossy(&data)
                );
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        bail!("{} listener did not confirm its bind", self.name)
    }

    async fn probe(&self, address: Ipv4Addr, port: u16) -> Result<CommandOutput> {
        let url = format!("http://{address}:{port}/");
        let request = serde_json::from_value(json!({"lease_id":self.name,"cwd":"/tmp","timeout_seconds":45,
            "command":["/usr/bin/curl","--disable","--noproxy","*","--ipv4","--max-time","4","--http1.0",
                "--silent","--show-error","--write-out","/%{num_connects}",url]}))?;
        match self.lease.control().exec(&request).await? {
            RunCommandResponse::Completed(result) if !result.timed_out.is_timed_out() => Ok(result),
            other => bail!(
                "authenticated {} probe of {address}:{port} did not complete: {other:?}",
                self.name
            ),
        }
    }

    async fn serving(&self, port: u16) -> Result<()> {
        let result = self.probe(self.address, port).await?;
        ensure!(
            result.exit_code == 0 && result.stdout == format!("{}/1", self.name).as_bytes(),
            "{} positive control failed on {}: {result:?}",
            self.name,
            self.address
        );
        Ok(())
    }

    async fn denied(&self, address: Ipv4Addr, port: u16) -> Result<()> {
        let result = self.probe(address, port).await?;
        ensure!(
            matches!(result.exit_code, 7 | 28) && result.stdout == b"/0",
            "{} reached {address}:{port} or produced an inconclusive result: {result:?}",
            self.name
        );
        Ok(())
    }
}

async fn verify_host_listener(address: SocketAddrV4, listener: &TcpListener) -> Result<()> {
    let client = TcpStream::connect(address).await?;
    let (mut accepted, _) = listener.accept().await?;
    accepted.write_all(b"host").await?;
    let mut response = [0; 4];
    let mut client = client;
    client.read_exact(&mut response).await?;
    ensure!(&response == b"host");
    Ok(())
}

async fn check(native: &NetworkFixture, peer: &NetworkFixture, executable: &[u8]) -> Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let port = listener.local_addr()?.port();
    let host = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
    verify_host_listener(host, &listener).await?;
    native.start_listener(native.address, port, executable).await?;
    let peer_port = if port == u16::MAX { port - 1 } else { port + 1 };
    peer.start_listener(peer.address, peer_port, executable).await?;
    native.serving(port).await?;
    peer.serving(peer_port).await?;
    for (source, peer, target_port) in [(native, peer, peer_port), (peer, native, port)] {
        source
            .denied(source.gateway, port)
            .await
            .context("virtual gateway exposed the host port")?;
        source
            .denied(peer.address, target_port)
            .await
            .context("peer isolation")?;
    }
    ensure!(
        tokio::time::timeout(Duration::from_millis(150), listener.accept())
            .await
            .is_err(),
        "guest traffic reached the host listener"
    );
    verify_host_listener(host, &listener).await?;
    native.serving(port).await?;
    peer.serving(peer_port).await
}

#[tokio::test]
#[ignore = "needs Apple silicon, a native Darwin guest image with curl and the signed test listener: set TROGON_DARWIN_NATIVE_MANIFEST and TROGON_DARWIN_NETWORK_LISTENER and use --ignored"]
async fn deny_all_isolates_host_and_native_peers() -> Result<()> {
    let executable =
        std::fs::read(SystemEnv.var_os("TROGON_DARWIN_NETWORK_LISTENER").context(
            "set TROGON_DARWIN_NETWORK_LISTENER to the signed arm64 fixtures/network_listener.c executable",
        )?)?;
    let mut native = NetworkFixture::launch("TROGON_DARWIN_NATIVE_MANIFEST", "native", &[]).await?;
    let mut peer = match NetworkFixture::launch("TROGON_DARWIN_NATIVE_MANIFEST", "peer", &[]).await {
        Ok(fixture) => fixture,
        Err(error) => {
            native.lease.stop().await?;
            return Err(error);
        }
    };
    let result = tokio::time::timeout(Duration::from_secs(240), check(&native, &peer, &executable)).await;
    let peer_cleanup = peer.lease.stop().await;
    let native_cleanup = native.lease.stop().await;
    peer_cleanup?;
    native_cleanup?;
    result??;
    Ok(())
}

async fn operator_preview(var: &str) -> Result<()> {
    let listener = std::fs::read(
        SystemEnv
            .var_os("TROGON_DARWIN_NETWORK_LISTENER")
            .context("set TROGON_DARWIN_NETWORK_LISTENER")?,
    )?;
    let mut fixture = NetworkFixture::launch(var, "native", &[18080]).await?;
    let control = fixture.lease.control().clone();
    let request = GuestPreviewRequest {
        lease_id: LeaseId::new(fixture.name),
        port: Port::new(18080)?,
        method: "GET".into(),
        path_and_query: "/app?preview=1".into(),
        headers: Vec::new(),
        body: Vec::new(),
    };
    let exercise = async {
        fixture.start_listener(Ipv4Addr::LOCALHOST, 18080, &listener).await?;
        let result = control.preview(&request).await?;
        ensure!(matches!(result, PreviewHttpResult::Completed(value) if value.status == 200 && value.body == fixture.name.as_bytes()), "guest preview did not return its own listener's response");
        for port in [18081, 8110, 8111] {
            let mut denied = request.clone();
            denied.port = Port::new(port)?;
            ensure!(matches!(control.preview(&denied).await?, PreviewHttpResult::PortNotExposed));
        }
        let mut foreign = request.clone();
        foreign.lease_id = LeaseId::new("different-lease");
        ensure!(matches!(control.preview(&foreign).await?, PreviewHttpResult::PortNotExposed));
        Ok::<(), anyhow::Error>(())
    }.await;
    fixture.lease.stop().await?;
    exercise?;
    ensure!(
        control.preview(&request).await.is_err(),
        "released guest still answers previews"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs Apple silicon, a native Darwin guest with application previews and the signed test listener: set TROGON_DARWIN_NATIVE_MANIFEST and TROGON_DARWIN_NETWORK_LISTENER and use --ignored"]
async fn native_application_preview() -> Result<()> {
    operator_preview("TROGON_DARWIN_NATIVE_MANIFEST").await
}
