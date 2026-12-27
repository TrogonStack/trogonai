use std::{collections::BTreeSet, process::Command, sync::Arc, time::Duration};

use a2a_auth_callout::credentials::oidc::{JwksOidcVerifier, OidcIssuerUrl, OidcRoots};
use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    routing::{get, post},
};
use axum_server::tls_rustls::RustlsConfig;
use board_domain::board::{AccessContext, Principal};
use board_runtime::access::Caller;
use board_server::auth::{Authority as _, SpiceDbRoots, TenantAuthority};
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair, KeyUsagePurpose};
use serde_json::json;
use tokio::{
    io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader},
    net::TcpListener,
    sync::mpsc,
};
use trogon_std::env::{ReadEnv as _, SystemEnv};

const TENANT: &str = "tenant";
const PROBE: &str = "BOARD_TEST_OUTBOUND_PROBE";
const PROBE_SPICEDB: &str = "BOARD_TEST_OUTBOUND_SPICEDB";
const ISSUER: &str = "https://issuer.example.invalid";
const REMOTE_SPICEDB: &str = "https://spicedb.example.invalid";

fn verifier() -> Result<Arc<JwksOidcVerifier>> {
    Ok(Arc::new(JwksOidcVerifier::with_static_jwks(
        OidcIssuerUrl::parse(ISSUER)?,
        vec!["board".into()],
        serde_json::from_value(json!({"keys": []}))?,
    )))
}

fn workload() -> Result<Caller> {
    Ok(Caller {
        credential_until: None,
        access: AccessContext {
            principal: Principal::Workload("workload".to_owned().try_into()?),
            github: None,
            groups: BTreeSet::new(),
            role_cap: BTreeSet::new(),
            delegated_cap: None,
        },
        can_create_board: false,
        profile: None,
        profile_details: None,
    })
}

async fn check_membership(authority: &TenantAuthority) -> Result<bool> {
    authority
        .is_vercel_project_member(&workload()?, "team", "production")
        .await
}

/// Records the request line of every connection and refuses it, so a client
/// that tunnels through the proxy fails fast after revealing its target.
async fn refusing_proxy() -> Result<(String, mpsc::UnboundedReceiver<String>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = format!("http://{}", listener.local_addr()?);
    let (seen, requests) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let mut socket = BufReader::new(socket);
            let mut line = String::new();
            if socket.read_line(&mut line).await.is_ok() {
                let _ = seen.send(line.trim_end().to_owned());
            }
            let _ = socket.get_mut().write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n").await;
        }
    });
    Ok((address, requests))
}

async fn direct_listener() -> Result<(u16, mpsc::UnboundedReceiver<()>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let (seen, connections) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((_socket, _)) = listener.accept().await {
            let _ = seen.send(());
        }
    });
    Ok((port, connections))
}

async fn probe_in_child(probe: &str, spicedb: &str, proxy: &[(&str, &str)]) -> Result<()> {
    let executable = std::env::current_exe()?;
    let mut command = Command::new(executable);
    command
        .args(["--exact", "outbound_probe_in_isolated_process", "--ignored"])
        .env_clear()
        .env(PROBE, probe)
        .env(PROBE_SPICEDB, spicedb);
    for (name, value) in proxy {
        command.env(name, value);
    }
    if let Some(profile) = SystemEnv.var_os("LLVM_PROFILE_FILE") {
        command.env("LLVM_PROFILE_FILE", profile);
    }
    let child = tokio::task::spawn_blocking(move || command.output()).await??;
    ensure!(
        child.status.success(),
        "outbound probe failed: {}{}",
        String::from_utf8_lossy(&child.stdout),
        String::from_utf8_lossy(&child.stderr)
    );
    Ok(())
}

async fn first_request(requests: &mut mpsc::UnboundedReceiver<String>) -> Result<String> {
    tokio::time::timeout(Duration::from_secs(5), requests.recv())
        .await?
        .context("the proxy closed before a request arrived")
}

#[tokio::test]
async fn oidc_discovery_tunnels_through_the_https_proxy() -> Result<()> {
    let (proxy, mut requests) = refusing_proxy().await?;

    probe_in_child("oidc", REMOTE_SPICEDB, &[("HTTPS_PROXY", &proxy)]).await?;

    assert_eq!(
        first_request(&mut requests).await?,
        "CONNECT issuer.example.invalid:443 HTTP/1.1"
    );
    Ok(())
}

#[tokio::test]
async fn spicedb_checks_tunnel_through_the_https_proxy() -> Result<()> {
    let (proxy, mut requests) = refusing_proxy().await?;
    let (port, _connections) = direct_listener().await?;
    let spicedb = format!("https://localhost:{port}");

    probe_in_child("spicedb", &spicedb, &[("HTTPS_PROXY", &proxy)]).await?;

    assert_eq!(
        first_request(&mut requests).await?,
        format!("CONNECT localhost:{port} HTTP/1.1")
    );
    Ok(())
}

#[tokio::test]
async fn no_proxy_sends_spicedb_checks_directly() -> Result<()> {
    let (proxy, mut requests) = refusing_proxy().await?;
    let (port, mut connections) = direct_listener().await?;
    let spicedb = format!("https://localhost:{port}");

    probe_in_child(
        "spicedb",
        &spicedb,
        &[("HTTPS_PROXY", &proxy), ("NO_PROXY", "localhost")],
    )
    .await?;

    tokio::time::timeout(Duration::from_secs(5), connections.recv())
        .await?
        .context("SpiceDB was not contacted directly")?;
    assert!(requests.try_recv().is_err(), "NO_PROXY must bypass the proxy");
    Ok(())
}

#[test]
#[ignore = "Runs in a subprocess to isolate the proxy environment"]
fn outbound_probe_in_isolated_process() -> Result<()> {
    let probe = SystemEnv.var(PROBE)?;
    let spicedb = SystemEnv.var(PROBE_SPICEDB)?;
    tokio::runtime::Runtime::new()?.block_on(async {
        match probe.as_str() {
            "oidc" => {
                let discovered = TenantAuthority::discover(ISSUER, "board", TENANT, &spicedb, "token".into()).await;
                ensure!(discovered.is_err(), "the refusing proxy must fail discovery");
            }
            "spicedb" => {
                let authority = TenantAuthority::with_verifier(verifier()?, TENANT, &spicedb, "token".into())?;
                ensure!(
                    check_membership(&authority).await.is_err(),
                    "the probe endpoint must fail the check"
                );
            }
            other => anyhow::bail!("unknown probe {other}"),
        }
        Ok(())
    })
}

struct PrivateServer {
    endpoint: String,
    ca: String,
}

/// Serves `routes` over HTTPS on loopback behind a CA no public root knows. `routes` receives the endpoint.
async fn private_server(routes: impl FnOnce(&str) -> Router) -> Result<PrivateServer> {
    trogon_std::tls::install_default_crypto_provider();
    let mut ca = CertificateParams::default();
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let ca = CertifiedIssuer::self_signed(ca, KeyPair::generate()?)?;
    let key = KeyPair::generate()?;
    let certificate = CertificateParams::new(vec!["localhost".into()])?.signed_by(&key, &*ca)?;
    let tls = RustlsConfig::from_pem(certificate.pem().into_bytes(), key.serialize_pem().into_bytes()).await?;

    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    listener.set_nonblocking(true)?;
    let endpoint = format!("https://localhost:{}", listener.local_addr()?.port());
    let routes = routes(&endpoint);
    let server = axum_server::from_tcp_rustls(listener, tls)?;
    tokio::spawn(async move { server.serve(routes.into_make_service()).await });
    Ok(PrivateServer { endpoint, ca: ca.pem() })
}

async fn private_spicedb() -> Result<PrivateServer> {
    private_server(|_| {
        Router::new().route(
            "/v1/permissions/check",
            post(|| async { Json(json!({"permissionship": "PERMISSIONSHIP_HAS_PERMISSION"})) }),
        )
    })
    .await
}

async fn private_issuer() -> Result<PrivateServer> {
    private_server(|issuer| {
        let discovery = json!({"issuer": issuer, "jwks_uri": format!("{issuer}/jwks")});
        Router::new()
            .route(
                "/.well-known/openid-configuration",
                get(move || async move { Json(discovery) }),
            )
            .route("/jwks", get(|| async { Json(json!({"keys": []})) }))
    })
    .await
}

async fn discover(issuer: &str, roots: &OidcRoots) -> Result<TenantAuthority> {
    TenantAuthority::discover_accepting(
        issuer,
        roots,
        vec!["board".into()],
        TENANT,
        REMOTE_SPICEDB,
        "token".into(),
    )
    .await
}

#[tokio::test]
async fn an_issuer_behind_a_private_ca_is_trusted_with_its_bundle() -> Result<()> {
    let issuer = private_issuer().await?;
    let roots = OidcRoots::from_pem(issuer.ca.as_bytes())?;

    discover(&issuer.endpoint, &roots).await?;
    JwksOidcVerifier::discover_trusting(OidcIssuerUrl::parse(&issuer.endpoint)?, vec!["board".into()], &roots)
        .await?
        .check_keys()
        .await?;
    Ok(())
}

#[tokio::test]
async fn an_issuer_behind_a_private_ca_is_refused_without_its_bundle() -> Result<()> {
    let issuer = private_issuer().await?;

    assert!(discover(&issuer.endpoint, &OidcRoots::default()).await.is_err());
    Ok(())
}

#[tokio::test]
async fn spicedb_behind_a_private_ca_is_trusted_with_its_bundle() -> Result<()> {
    let spicedb = private_spicedb().await?;
    let authority = TenantAuthority::with_verifier(verifier()?, TENANT, &spicedb.endpoint, "token".into())?
        .with_spicedb_roots(SpiceDbRoots::from_pem(spicedb.ca.as_bytes())?)?;

    assert!(check_membership(&authority).await?);
    Ok(())
}

#[tokio::test]
async fn spicedb_behind_a_private_ca_is_refused_without_its_bundle() -> Result<()> {
    let spicedb = private_spicedb().await?;
    let authority = TenantAuthority::with_verifier(verifier()?, TENANT, &spicedb.endpoint, "token".into())?;

    assert!(check_membership(&authority).await.is_err());
    Ok(())
}

#[test]
fn a_spicedb_bundle_without_certificates_is_rejected() {
    assert!(SpiceDbRoots::from_pem(b"not a certificate").is_err());
}
