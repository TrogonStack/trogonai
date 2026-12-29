use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use rand_core::OsRng;
use rsa::{RsaPrivateKey, pkcs1::EncodeRsaPrivateKey, traits::PublicKeyParts};
use std::time::UNIX_EPOCH;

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
    project: String,
    pub person_id: String,
    server: JoinHandle<()>,
}

impl Issuer {
    pub(super) fn membership_key(&self) -> String {
        membership_key_for(&self.project, &self.person_id)
    }

    /// Serves discovery and JWKS on a dynamic loopback port, then signs one
    /// ephemeral viewer bearer that verifies under the fixture CA.
    pub(super) async fn start(project: &str) -> Result<Self> {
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
            Ok::<_, anyhow::Error>((headers, actor.principal_id().as_str().to_owned()))
        }
        .await;

        let (headers, person_id) = match built {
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
            project: project.to_owned(),
            person_id,
            server,
        })
    }
}

impl Drop for Issuer {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn signed_viewer(issuer: &str, audience: &str) -> Result<(serde_json::Value, HeaderMap)> {
    let (jwks, [headers]) = signed_subjects(issuer, audience, ["viewer"])?;
    Ok((jwks, headers))
}

/// Signs distinct OIDC subjects with one fixture RSA key so they share a JWKS.
pub(crate) fn signed_subjects<const N: usize>(
    issuer: &str,
    audience: &str,
    subjects: [&str; N],
) -> Result<(serde_json::Value, [HeaderMap; N])> {
    anyhow::ensure!(!subjects.is_empty(), "at least one subject");
    let key = RsaPrivateKey::new(&mut OsRng, 2048)?;
    let jwks = json!({"keys": [{
        "kty":"RSA","alg":"RS256","kid":"fixture","use":"sig",
        "n":URL_SAFE_NO_PAD.encode(key.n().to_bytes_be()),
        "e":URL_SAFE_NO_PAD.encode(key.e().to_bytes_be()),
    }]});
    let mut metadata = Header::new(Algorithm::RS256);
    metadata.kid = Some("fixture".into());
    let now = UNIX_EPOCH.elapsed()?.as_secs();
    let encoding = EncodingKey::from_rsa_der(key.to_pkcs1_der()?.as_bytes());
    let mut headers = std::array::from_fn(|_| HeaderMap::new());
    for (subject, map) in subjects.into_iter().zip(&mut headers) {
        anyhow::ensure!(!subject.trim().is_empty(), "blank subject");
        let claims = json!({"iss":issuer, "aud":audience, "sub":subject, "iat":now, "exp":now+600});
        let token = encode(&metadata, &claims, &encoding)?;
        let mut bearer = format!("Bearer {token}").parse::<axum::http::HeaderValue>()?;
        bearer.set_sensitive(true);
        map.insert(axum::http::header::AUTHORIZATION, bearer);
    }
    Ok((jwks, headers))
}
