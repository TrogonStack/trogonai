//! App-installation token minting (ADR#0097).
//!
//! The provider-specific mint endpoint is not yet part of a reviewed
//! ConnectorRelease, so wiring must refuse this method until a release can
//! pin it. The effect itself is implemented against an explicit
//! [`InstallationMintProfile`] supplied by custody; it never assumes a
//! provider host.

use std::collections::HashSet;
use std::time::SystemTime;

use trogon_std::SecretString;

use super::oauth_wire::{self, RequestBuildError, TOKEN_REQUEST_TIMEOUT};
use super::{
    ProviderGrantEffects, ProviderGrantError, ProviderHttp, VerifiedWriteAheadIntent,
    egress::{ProviderAuthorization, ProviderRequestBody, TokenEndpoint},
};

#[derive(Clone, Debug)]
pub struct InstallationMintProfile {
    pub token_endpoint: TokenEndpoint,
    pub accept: String,
    pub extra_headers: Vec<(String, String)>,
}

impl InstallationMintProfile {
    /// # Errors
    ///
    /// [`RequestBuildError`] when the profile would let a caller override
    /// transport-owned headers.
    pub fn new(
        token_endpoint: TokenEndpoint,
        accept: impl Into<String>,
        extra_headers: Vec<(String, String)>,
    ) -> Result<Self, RequestBuildError> {
        let profile = Self {
            token_endpoint,
            accept: accept.into(),
            extra_headers,
        };
        profile.validate()?;
        Ok(profile)
    }

    fn validate(&self) -> Result<(), RequestBuildError> {
        if self.accept.is_empty()
            || self
                .accept
                .bytes()
                .any(|byte| byte.is_ascii_control() || byte == b'\r' || byte == b'\n')
        {
            return Err(RequestBuildError::InvalidFixedParameter("accept".to_owned()));
        }
        let mut names = HashSet::new();
        for (name, value) in &self.extra_headers {
            let lower = name.to_ascii_lowercase();
            if !names.insert(lower.clone())
                || matches!(
                    lower.as_str(),
                    "authorization" | "host" | "content-length" | "content-type" | "accept" | "transfer-encoding"
                )
                || reqwest::header::HeaderName::from_bytes(name.as_bytes()).is_err()
                || reqwest::header::HeaderValue::from_str(value).is_err()
            {
                return Err(RequestBuildError::InvalidFixedParameter(name.clone()));
            }
        }
        Ok(())
    }
}

#[derive(Debug)]
pub struct AppInstallationRequest {
    pub intent: VerifiedWriteAheadIntent,
    pub profile: InstallationMintProfile,
    /// The app JWT, signed by custody. It is used once as a bearer token and
    /// never stored.
    pub app_jwt: SecretString,
    pub repositories: Vec<String>,
    pub permissions: Vec<(String, String)>,
}

#[derive(Clone, Debug)]
pub struct AppInstallationToken {
    pub token: SecretString,
    pub expires_at: SystemTime,
}

impl<H: ProviderHttp> ProviderGrantEffects<H> {
    /// Mints an installation token. ADR#0097 makes this safe to retry after a
    /// lost response; this effect still performs exactly one call.
    pub async fn app_installation(
        &self,
        request: AppInstallationRequest,
    ) -> Result<AppInstallationToken, ProviderGrantError> {
        request.intent.require(super::ProviderOperation::AppInstallation)?;
        let AppInstallationRequest {
            profile,
            app_jwt,
            repositories,
            permissions,
            ..
        } = request;
        profile.validate().map_err(ProviderGrantError::InvalidRequest)?;
        let mut body = serde_json::Map::new();
        if !repositories.is_empty() {
            body.insert(
                "repositories".to_owned(),
                serde_json::Value::Array(
                    repositories
                        .into_iter()
                        .map(serde_json_string)
                        .collect::<Result<Vec<_>, _>>()?,
                ),
            );
        }
        if !permissions.is_empty() {
            let mut permission_map = serde_json::Map::new();
            for (name, access) in permissions {
                if name.is_empty()
                    || access.is_empty()
                    || permission_map
                        .insert(name.clone(), serde_json::Value::String(access))
                        .is_some()
                {
                    return Err(ProviderGrantError::InvalidRequest(
                        RequestBuildError::InvalidFixedParameter(name),
                    ));
                }
            }
            body.insert("permissions".to_owned(), serde_json::Value::Object(permission_map));
        }
        let body = serde_json::to_vec(&serde_json::Value::Object(body))
            .map_err(|_| ProviderGrantError::InvalidRequest(RequestBuildError::InvalidMapping))?;
        let http_request = super::egress::ProviderHttpRequest {
            endpoint: profile.token_endpoint,
            authorization: ProviderAuthorization::Bearer(app_jwt),
            body: ProviderRequestBody::Json(body),
            accept: profile.accept,
            extra_headers: profile.extra_headers,
            timeout: TOKEN_REQUEST_TIMEOUT,
        };
        let http_response = oauth_wire::execute(&self.http, http_request, true).await?;
        parse_installation_token(&http_response.body).map_err(|_| oauth_wire::malformed_success(true))
    }
}

fn serde_json_string(value: String) -> Result<serde_json::Value, ProviderGrantError> {
    if value.is_empty() {
        return Err(ProviderGrantError::InvalidRequest(
            RequestBuildError::InvalidFixedParameter("repositories".to_owned()),
        ));
    }
    Ok(serde_json::Value::String(value))
}

fn parse_installation_token(body: &[u8]) -> Result<AppInstallationToken, oauth_wire::ResponseFailure> {
    let document = oauth_wire::parse_json_document(body)?;
    let token = oauth_wire::optional(&document, "/token")?
        .ok_or(oauth_wire::ResponseFailure::Malformed)?
        .as_nonempty_string()?;
    let expires_at = oauth_wire::optional(&document, "/expires_at")?
        .ok_or(oauth_wire::ResponseFailure::Malformed)?
        .as_nonempty_string()?;
    let expires_at = time::OffsetDateTime::parse(&expires_at, &time::format_description::well_known::Rfc3339)
        .map_err(|_| oauth_wire::ResponseFailure::Malformed)?;
    Ok(AppInstallationToken {
        token: SecretString::new(token).map_err(|_| oauth_wire::ResponseFailure::Malformed)?,
        expires_at: SystemTime::from(expires_at),
    })
}

/// The reviewed release has no installation mint profile yet (ADR#0097
/// requires one before a provider can be enabled), so wiring must refuse
/// app installation instead of guessing an endpoint.
///
/// # Errors
///
/// Always [`ProviderGrantError::UnsupportedMethod`].
pub fn installation_mint_profile_from_release(
    _release: &trogonai_proto::connections::catalog::v1alpha1::ConnectorDefinition,
) -> Result<InstallationMintProfile, ProviderGrantError> {
    Err(ProviderGrantError::UnsupportedMethod(
        "app installation mint profile is not in the reviewed release",
    ))
}
