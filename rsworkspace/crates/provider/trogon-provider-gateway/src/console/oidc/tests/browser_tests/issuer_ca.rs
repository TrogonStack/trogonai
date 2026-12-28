use super::*;
use crate::cli::{Cli, Command};
use crate::console::{ConsoleError, initialize};
use axum::extract::ConnectInfo;
use clap::Parser;
use proxy_tests::{authorized, proxy_claims};
use std::net::SocketAddr;
use std::path::Path;

async fn start(issuer: &Issuer, mode: &str, ca: &Path) -> Result<Router, ConsoleError> {
    let tenant = tenant();
    let cli = Cli::try_parse_from([
        "trogon-provider-gateway",
        "serve-provider-console",
        "--origin",
        CONSOLE,
        "--port",
        "8081",
        "--tenant",
        tenant.as_str(),
        "--issuer",
        &issuer.issuer,
        "--issuer-ca-file",
        ca.to_str().unwrap(),
        "--auth-mode",
        mode,
        if mode == "direct-oidc" {
            "--client-id"
        } else {
            "--proxy-audience"
        },
        CLIENT,
    ])
    .unwrap();
    let Some(Command::ServeProviderConsole { auth, .. }) = cli.command else {
        panic!("expected a Console command");
    };
    let relay = Relay {
        tenant,
        nats: NatsConfig::from_url("nats://localhost:4222"),
    };
    initialize(CONSOLE, auth.config(CONSOLE)?, None, public_origin(CONSOLE)?, relay).await
}

async fn discover(issuer: &Issuer, mode: &str) -> Router {
    let bundle = tempfile::NamedTempFile::new().unwrap();
    let previous = Issuer::new().await;
    std::fs::write(bundle.path(), previous.ca + &issuer.ca).unwrap();
    let (app, _) = tokio::join!(
        start(issuer, mode, bundle.path()),
        issuer.respond(
            "GET /oidc/.well-known/openid-configuration",
            "200 OK",
            issuer.metadata()
        ),
    );
    app.expect("the issuer is trusted by the second certificate in the configured bundle")
}

#[tokio::test]
async fn direct_login_uses_the_bundle_for_discovery_token_exchange_and_signing_keys() {
    let issuer = Issuer::new().await;
    let app = discover(&issuer, "direct-oidc").await;
    let active = login(&app, &issuer, "other=1", "person.example").await;
    send(&app, post("/auth/session", &active), StatusCode::NO_CONTENT).await;
}

#[tokio::test]
async fn bearer_modes_use_the_bundle_for_discovery_and_signing_keys() {
    let issuer = Issuer::new().await;
    let token = sign(&issuer, &proxy_claims(&issuer));
    for mode in ["trusted-proxy", "jwt-only"] {
        let app = discover(&issuer, mode).await;
        let (request, status) = if mode == "trusted-proxy" {
            let request = Request::get("/auth/session")
                .extension(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 8080))))
                .body(Body::empty())
                .unwrap();
            (request, StatusCode::OK)
        } else {
            // Only an admitted caller can reach the missing provider policy.
            send(&app, post("/auth/provider/status", ""), StatusCode::UNAUTHORIZED).await;
            (post("/auth/provider/status", ""), StatusCode::NOT_FOUND)
        };
        tokio::join!(
            send(&app, authorized(request, &token), status),
            issuer.respond("GET /oidc/jwks", "200 OK", signing_keys(&issuer)),
        );
    }
}

#[tokio::test]
async fn unrelated_ca_cannot_authorize_an_issuer() {
    let issuer = Issuer::new().await;
    let other = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(other.path(), Issuer::new().await.ca).unwrap();
    for mode in ["direct-oidc", "trusted-proxy", "jwt-only"] {
        let (app, handshake) = tokio::join!(start(&issuer, mode, other.path()), issuer.accept_tls());
        assert!(handshake.is_err());
        assert!(matches!(app, Err(ConsoleError::Discovery)));
    }
}

#[tokio::test]
async fn unusable_files_stop_startup_before_discovery() {
    let issuer = Issuer::new().await;
    let dir = tempfile::tempdir().unwrap();
    for mode in ["direct-oidc", "trusted-proxy", "jwt-only"] {
        let ca = dir.path().join(mode);
        assert!(matches!(
            start(&issuer, mode, &ca).await,
            Err(ConsoleError::IssuerCa(_))
        ));
        for invalid in ["", "-----BEGIN CERTIFICATE-----\n!\n-----END CERTIFICATE-----\n"] {
            std::fs::write(&ca, invalid).unwrap();
            assert!(matches!(
                start(&issuer, mode, &ca).await,
                Err(ConsoleError::Configuration)
            ));
        }
    }
}
