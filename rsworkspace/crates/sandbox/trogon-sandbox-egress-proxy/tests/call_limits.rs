//! A request rule that allows up to a call limit, enforced end to end on the
//! explicit proxy's plain-HTTP path.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use trogon_sandbox_contract::{
    AllowRange, EgressViolation, EgressViolationReason, LeaseId, NetworkPolicy, RequestRule,
};
use trogon_sandbox_egress_proxy::ingress::{ListenAddress, Listener, ProxyToken};
use trogon_sandbox_egress_proxy::server::{BoundAddress, ProxyServer};
use trogon_sandbox_egress_proxy::tls_ca::{PermittedDomains, SandboxCa, install_default_crypto_provider};
use trogon_sandbox_egress_proxy::violation::{
    ViolationPublishError, ViolationRateLimit, ViolationReporter, ViolationSink,
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const TOKEN: &str = "lease-token-value";

#[derive(Default)]
struct Violations(Mutex<Vec<Vec<u8>>>);

#[async_trait::async_trait]
impl ViolationSink for Violations {
    async fn publish(&self, _subject: String, payload: Vec<u8>) -> Result<(), ViolationPublishError> {
        self.0
            .lock()
            .map_err(|_| ViolationPublishError("violation lock poisoned".to_string()))?
            .push(payload);
        Ok(())
    }
}

/// An upstream that answers every request `200` and counts the requests it saw.
async fn upstream() -> TestResult<(u16, Arc<Mutex<usize>>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let seen = Arc::new(Mutex::new(0));
    let counter = seen.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let counter = counter.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 1024];
                while !buf.windows(4).any(|window| window == b"\r\n\r\n") {
                    match stream.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(read) => buf.extend_from_slice(&chunk[..read]),
                    }
                }
                if let Ok(mut seen) = counter.lock() {
                    *seen += 1;
                }
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                    .await;
                let _ = stream.shutdown().await;
            });
        }
    });
    Ok((port, seen))
}

async fn post(proxy: SocketAddr, upstream: u16) -> TestResult<String> {
    let mut client = TcpStream::connect(proxy).await?;
    let request = format!(
        "POST http://127.0.0.1:{upstream}/upload HTTP/1.1\r\nHost: 127.0.0.1:{upstream}\r\nProxy-Authorization: Basic {}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        STANDARD.encode(format!("sandbox:{TOKEN}"))
    );
    client.write_all(request.as_bytes()).await?;
    let mut reply = Vec::new();
    let _ = client.read_to_end(&mut reply).await;
    Ok(String::from_utf8_lossy(&reply).into_owned())
}

#[tokio::test]
async fn the_request_past_a_rules_call_limit_is_refused_and_reported() -> TestResult {
    let rule: RequestRule = serde_json::from_value(serde_json::json!({
        "action": {"allow_up_to": {"maximum": 2, "window_seconds": 3600}},
        "methods": ["POST"],
        "path_prefix": "/upload",
    }))?;
    let policy = NetworkPolicy::UserDefined {
        rules: vec![],
        allow_ranges: vec![AllowRange::new("127.0.0.0/8")?],
        deny_ranges: vec![],
        denied_domains: vec![],
        opaque_tunnels: trogon_sandbox_contract::OpaqueTunnelPolicy::Allow,
        request_rules: vec![rule],
    };
    install_default_crypto_provider();
    let ca = SandboxCa::generate(PermittedDomains::from_rules(&[])?)?;
    let violations = Arc::new(Violations::default());
    let reporter = Arc::new(ViolationReporter::new(
        LeaseId::new("lease-1"),
        violations.clone(),
        ViolationRateLimit::default(),
    ));
    let listener = Listener::bind(&ListenAddress::parse("127.0.0.1:0")).await?;
    let server = ProxyServer::builder(policy, ca)
        .explicit(listener, ProxyToken::new(TOKEN)?)
        .violations(reporter)
        .start()?;
    let proxy = match server.explicit_addr() {
        Some(BoundAddress::Tcp(addr)) => *addr,
        other => return Err(format!("{other:?}").into()),
    };
    let (port, seen) = upstream().await?;

    for attempt in 1..=2 {
        let reply = post(proxy, port).await?;
        assert!(reply.starts_with("HTTP/1.1 200 "), "request {attempt}: {reply}");
    }
    let refused = post(proxy, port).await?;
    assert!(refused.starts_with("HTTP/1.1 429 "), "{refused}");
    assert!(refused.contains("2 requests in 3600 seconds"), "{refused}");
    assert_eq!(*seen.lock().map_err(|_| "count lock poisoned")?, 2);
    server.shutdown(std::time::Duration::from_millis(200)).await?;

    let reported = violations.0.lock().map_err(|_| "violation lock poisoned")?.clone();
    let reasons = reported
        .iter()
        .map(|payload| serde_json::from_slice::<EgressViolation>(payload).map(|violation| violation.reason))
        .collect::<Result<Vec<_>, _>>()?;
    assert!(
        reasons.contains(&EgressViolationReason::CallLimitReached),
        "{reasons:?}"
    );
    Ok(())
}
