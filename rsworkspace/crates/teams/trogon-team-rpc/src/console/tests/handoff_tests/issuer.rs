use super::super::signed_viewer;

use a2a_auth_callout::credentials::oidc::OidcRoots;
use anyhow::Result;
use axum::{Json, Router, http::HeaderMap, routing::get};
use axum_server::tls_rustls::RustlsConfig;
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair, KeyUsagePurpose};
use serde_json::json;
use tokio::task::JoinHandle;
use trogon_dashboard_auth::{DashboardAuthentication, proxy::TrustedProxy};
use trogon_project_membership_domain::membership_key_for;

const AUDIENCE: &str = "console";
const ORIGIN: &str = "https://console.example";
const TENANT: &str = "demo";

/// Loopback HTTPS OIDC discovery fixture for packaged Team host tests.
pub(super) struct Issuer {
    pub endpoint: String,
    pub ca: String,
    pub headers: HeaderMap,
    pub membership_key: String,
    server: JoinHandle<()>,
}

impl Issuer {
    /// Serves discovery and JWKS on a dynamic loopback port, then signs one
    /// ephemeral viewer bearer that verifies under the fixture CA.
    pub(super) async fn start() -> Result<Self> {
        trogon_std::tls::install_default_crypto_provider();

        let mut ca = CertificateParams::default();
        ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        ca.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let ca = CertifiedIssuer::self_signed(ca, KeyPair::generate()?)?;
        let key = KeyPair::generate()?;
        let certificate = CertificateParams::new(vec!["127.0.0.1".into()])?.signed_by(&key, &*ca)?;
        let tls = RustlsConfig::from_pem(certificate.pem().into_bytes(), key.serialize_pem().into_bytes()).await?;
        let ca_pem = ca.pem();

        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let endpoint = format!("https://127.0.0.1:{}", listener.local_addr()?.port());
        let discovery = json!({
            "issuer": endpoint.clone(),
            "jwks_uri": format!("{endpoint}/jwks"),
        });
        let (jwks, headers) = signed_viewer(&endpoint, AUDIENCE)?;
        let routes = Router::new()
            .route(
                "/.well-known/openid-configuration",
                get(move || async move { Json(discovery) }),
            )
            .route("/jwks", get(move || async move { Json(jwks) }));
        let server = axum_server::from_tcp_rustls(listener, tls)?;
        let server = tokio::spawn(async move {
            let _ = server.serve(routes.into_make_service()).await;
        });

        let built = async {
            let auth = DashboardAuthentication::trusted_proxy("teams", "edge", &endpoint, AUDIENCE, ORIGIN)?;
            anyhow::ensure!(
                TrustedProxy::discover(&auth, TENANT).await.is_err(),
                "private issuer accepted without its CA"
            );
            let roots = OidcRoots::from_pem(ca_pem.as_bytes())?;
            let proxy = TrustedProxy::discover_trusting(&auth, TENANT, &roots).await?;
            let actor = proxy
                .authenticate(&headers)
                .await?
                .credential()
                .claims()
                .subject_principal()?;
            let membership_key = membership_key_for("shop", actor.principal_id().as_str());
            Ok::<_, anyhow::Error>((headers, membership_key))
        }
        .await;

        let (headers, membership_key) = match built {
            Ok(values) => values,
            Err(error) => {
                server.abort();
                return Err(error);
            }
        };

        Ok(Self {
            endpoint,
            ca: ca_pem,
            headers,
            membership_key,
            server,
        })
    }
}

impl Drop for Issuer {
    fn drop(&mut self) {
        self.server.abort();
    }
}
