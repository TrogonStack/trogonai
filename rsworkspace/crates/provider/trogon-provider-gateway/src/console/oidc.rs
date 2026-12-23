//! Public-client OIDC for one operator-configured issuer and tenant.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use a2a_auth_callout::credentials::oidc::{BearerToken, JwksOidcVerifier, OidcIssuerUrl, OidcVerifier};
use a2a_auth_callout::{AudienceAccount, jwt::ExternalSubject};
use trogon_dashboard_auth::{DashboardAuthentication, GatewaySessionSpec, OidcSpec, PublicDashboardAuthentication};
use trogon_identity_types::{PrincipalKind, SubjectPrincipal};
use trogon_oidc::{OidcClient, OidcError as SharedOidcError};
use trogon_secrets_client::TenantAccount;
use url::Url;

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(redundant_module_path, reason = "keep OIDC constants beside the OIDC implementation")
)]
#[path = "oidc/constants.rs"]
mod constants;

use super::sessions::Credential;

#[derive(Debug, thiserror::Error)]
pub enum OidcError {
    #[error("invalid Console OIDC settings")]
    Configuration,
    #[error("Console OIDC discovery failed")]
    Discovery,
    #[error("Console OIDC request failed")]
    Request,
    #[error("Console OIDC login was rejected")]
    Rejected,
}

pub(super) struct Oidc {
    client: OidcClient,
    pub(super) issuer: String,
    client_id: String,
    issuer_url: OidcIssuerUrl,
    account: AudienceAccount,
    callback: Url,
    owner: Option<ExternalSubject>,
    pub(super) authentication: PublicDashboardAuthentication,
}

fn transport() -> oidc_reqwest::ClientBuilder {
    oidc_reqwest::Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(oidc_reqwest::redirect::Policy::none())
        .retry(oidc_reqwest::retry::never())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(10))
}

impl Oidc {
    fn authentication_contract(
        issuer: &str,
        client_id: &str,
        origin: &str,
    ) -> Result<DashboardAuthentication, OidcError> {
        DashboardAuthentication::direct_oidc(
            "console",
            "oidc",
            OidcSpec {
                issuer: issuer.to_owned(),
                client_id: client_id.to_owned(),
                client_secret_ref: None,
                callback_path: "/auth/callback".to_owned(),
                scopes: vec!["openid".to_owned()],
            },
            origin,
            GatewaySessionSpec {
                max_age_seconds: 60 * 60,
                idle_timeout_seconds: 60 * 60,
            },
        )
        .map_err(|_| OidcError::Configuration)
    }

    pub(super) async fn discover(
        issuer: &str,
        client_id: &str,
        origin: &str,
        tenant: &TenantAccount,
        owner: Option<ExternalSubject>,
        ca_pem: Option<&[u8]>,
    ) -> Result<Self, OidcError> {
        let authentication = Self::authentication_contract(issuer, client_id, origin)?.public_view();
        let mut builder = transport();
        if let Some(pem) = ca_pem {
            let roots = oidc_reqwest::Certificate::from_pem_bundle(pem).map_err(|_| OidcError::Configuration)?;
            let [root] = roots.try_into().map_err(|_| OidcError::Configuration)?;
            builder = builder.tls_certs_only([root]);
        }
        let http = builder.build().map_err(|_| OidcError::Configuration)?;
        let client = OidcClient::discover_with_client(http, issuer)
            .await
            .map_err(map_discovery_error)?;
        let issuer_url = https_url(issuer).ok_or(OidcError::Configuration)?;
        let issuer_url_for_verifier = OidcIssuerUrl::parse(issuer).map_err(|_| OidcError::Configuration)?;
        let callback = callback_url(origin)?;
        if client.metadata().issuer != issuer
            || !same_origin(&issuer_url, &client.metadata().authorization_endpoint)
            || !same_origin(&issuer_url, &client.metadata().token_endpoint)
            || !same_origin(&issuer_url, &client.metadata().jwks_uri)
            || client_id.chars().any(char::is_control)
        {
            return Err(OidcError::Discovery);
        }
        TenantAccount::parse(tenant.as_str()).map_err(|_| OidcError::Configuration)?;
        let account = AudienceAccount::try_new(tenant.as_str()).map_err(|_| OidcError::Configuration)?;
        Ok(Self {
            client,
            issuer: issuer.to_owned(),
            client_id: client_id.to_owned(),
            issuer_url: issuer_url_for_verifier,
            account,
            callback,
            owner,
            authentication,
        })
    }

    pub(super) fn authorize_url(&self, state: &str, nonce: &str, verifier: &str) -> Url {
        let mut url = self
            .client
            .authorization_with_values(
                &self.client_id,
                self.callback.as_str(),
                &["openid"],
                state,
                nonce,
                verifier,
            )
            .expect("Console session generated valid OIDC bindings")
            .url()
            .clone();
        if self.owner.is_none() {
            url.query_pairs_mut().append_pair("prompt", "select_account");
        }
        url
    }

    pub(super) async fn exchange(
        &self,
        code: &str,
        state: &str,
        verifier: &str,
        nonce: &str,
    ) -> Result<(SubjectPrincipal, SystemTime, Credential), OidcError> {
        let attempt = self
            .client
            .authorization_with_values(
                &self.client_id,
                self.callback.as_str(),
                &["openid"],
                state,
                nonce,
                verifier,
            )
            .map_err(|_| OidcError::Rejected)?;
        let response = self
            .client
            .exchange_code(&attempt, state, code, None)
            .await
            .map_err(|_| OidcError::Request)?;
        let token = response.id_token.ok_or(OidcError::Rejected)?;
        let claims = self
            .client
            .verify_id_token(&token, &attempt)
            .await
            .map_err(|_| OidcError::Rejected)?;
        let jwks = self.client.fetch_jwks_json().await.map_err(|_| OidcError::Rejected)?;
        let jwks = serde_json::from_value(jwks).map_err(|_| OidcError::Rejected)?;
        let verifier = JwksOidcVerifier::with_static_jwks(self.issuer_url.clone(), vec![self.client_id.clone()], jwks);
        let credential = verifier
            .verify(&BearerToken::new(token.clone()), &self.account)
            .await
            .map_err(|_| OidcError::Rejected)?;
        let person = credential
            .claims()
            .subject_principal()
            .map_err(|_| OidcError::Rejected)?;
        if person.kind() != PrincipalKind::Person {
            return Err(OidcError::Rejected);
        }
        if self
            .owner
            .as_ref()
            .is_some_and(|owner| ExternalSubject::new(&claims.subject).ok().as_ref() != Some(owner))
        {
            return Err(OidcError::Rejected);
        }
        let now = SystemTime::now();
        let issued = UNIX_EPOCH
            .checked_add(Duration::from_secs(claims.issued_at))
            .ok_or(OidcError::Rejected)?;
        if now.duration_since(issued).map_err(|_| OidcError::Rejected)? > constants::MAX_ISSUANCE_AGE {
            return Err(OidcError::Rejected);
        }
        let expiry = UNIX_EPOCH
            .checked_add(Duration::from_secs(claims.expires_at))
            .ok_or(OidcError::Rejected)?;
        Ok((person, expiry, Credential::new(token)))
    }
}

fn map_discovery_error(error: SharedOidcError) -> OidcError {
    match error {
        SharedOidcError::Http(_)
        | SharedOidcError::HttpStatus(_)
        | SharedOidcError::TokenResponse(_)
        | SharedOidcError::Jwks(_) => OidcError::Request,
        SharedOidcError::Metadata(_)
        | SharedOidcError::InvalidDiscoveryEndpoint
        | SharedOidcError::InvalidEndpoint
        | SharedOidcError::IssuerMismatch
        | SharedOidcError::AuthorizationCodeUnsupported
        | SharedOidcError::PkceUnsupported => OidcError::Discovery,
        _ => OidcError::Configuration,
    }
}

fn callback_url(origin: &str) -> Result<Url, OidcError> {
    let mut callback = https_url(origin).ok_or(OidcError::Configuration)?;
    if callback.path() != "/" {
        return Err(OidcError::Configuration);
    }
    callback.set_path("/auth/callback");
    Ok(callback)
}

fn https_url(raw: &str) -> Option<Url> {
    let authority = raw.strip_prefix("https://")?.split('/').next()?;
    if authority.is_empty()
        || authority.contains('@')
        || raw.chars().any(|c| c.is_control() || c.is_whitespace() || c == '\\')
    {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    (url.has_host()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none())
    .then_some(url)
}

fn same_origin(issuer: &Url, endpoint: &str) -> bool {
    Url::parse(endpoint).is_ok_and(|endpoint| endpoint.origin() == issuer.origin())
}
