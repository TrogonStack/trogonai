use std::sync::LazyLock;

use buffa::Message as _;
use sha2::{Digest as _, Sha256};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ConnectorReleaseRef, Issuer, ProviderSubjectKind,
};
use trogonai_connections_proto::catalog::state::v1alpha1::ConnectorRelease;
use trogonai_connections_proto::catalog::v1alpha1 as catalog_v1;
use trogonai_connections_proto::catalog::v1alpha1::ConnectorReleaseStanding;

use trogon_connector_control::authorization_attempts::IdentityError;

mod constants;

pub use constants::{
    LINEAR_ACCOUNT_ID_POINTER, LINEAR_GRAPHQL_HOST, LINEAR_GRAPHQL_PATH, LINEAR_GRAPHQL_PORT, LINEAR_IDENTITY_QUERY,
    LINEAR_ISSUER, LINEAR_ORGANIZATION_ID_POINTER, REVIEWED_LINEAR_IDENTITY_QUERY,
};

pub use IdentityQuery as LinearIdentityQuery;

/// A provider request from the worker's reviewed catalog.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IdentityQuery {
    pub host: &'static str,
    pub port: u16,
    pub path: &'static str,
    pub document: &'static str,
}

/// An exact HTTPS GET destination. No query string or caller-provided headers.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IdentityGet {
    pub host: &'static str,
    pub port: u16,
    pub path: &'static str,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Deserialize)]
#[serde(rename_all = "snake_case", bound(deserialize = "'de: 'static"))]
pub(super) enum ReviewedRequest {
    Graphql(IdentityQuery),
    HttpGet(IdentityGet),
}

impl ReviewedRequest {
    pub(super) fn url(&self) -> Result<reqwest::Url, IdentityError> {
        match self {
            Self::Graphql(query) => query.url(),
            Self::HttpGet(destination) => destination.url(),
        }
    }
}

/// Independent of the caller and the release. A valid digest alone cannot
/// authorize a new destination for a staged bearer credential.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReviewedProfile {
    issuer: &'static str,
    authorization_url: &'static str,
    exchange_url: &'static str,
    revocation_url: Option<&'static str>,
    scope_separator: ScopeSeparator,
    required_scopes: Vec<&'static str>,
    authorization_parameters: Vec<(&'static str, &'static str)>,
    pub request: ReviewedRequest,
    pub account_pointer: &'static str,
    pub organization_pointer: &'static str,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum ScopeSeparator {
    Comma,
    Space,
}

impl IdentityQuery {
    pub(super) fn url(&self) -> Result<reqwest::Url, IdentityError> {
        IdentityGet {
            host: self.host,
            port: self.port,
            path: self.path,
        }
        .url()
    }
}

impl IdentityGet {
    pub(super) fn url(&self) -> Result<reqwest::Url, IdentityError> {
        let invalid_url = || invalid("invalid reviewed identity destination");
        let url = reqwest::Url::parse(&format!("https://{}:{}{}", self.host, self.port, self.path))
            .map_err(|_| invalid_url())?;
        if url.domain() != Some(self.host)
            || self.port == 0
            || url.port_or_known_default() != Some(self.port)
            || !url.username().is_empty()
            || url.password().is_some()
            || url.path() != self.path
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(invalid_url());
        }
        Ok(url)
    }
}

static PROFILES: LazyLock<Result<Vec<ReviewedProfile>, serde_json::Error>> =
    LazyLock::new(|| serde_json::from_str(include_str!("profile/reviewed.json")));

pub(super) fn profiles() -> Result<&'static [ReviewedProfile], IdentityError> {
    PROFILES
        .as_deref()
        .map_err(|_| invalid("invalid reviewed identity profiles"))
}

pub(super) fn validate_release<'a>(
    profiles: &'a [ReviewedProfile],
    release: &ConnectorRelease,
    expected_release: &ConnectorReleaseRef,
    expected_probe: &catalog_v1::IdentityProbe,
    expected_issuer: &Issuer,
) -> Result<&'a ReviewedProfile, IdentityError> {
    if release.release_id.as_option() != expected_release.release_id.as_option()
        || release.definition_digest.as_option() != expected_release.definition_digest.as_option()
        || release.resource_parent.as_option() != expected_release.resource_parent.as_option()
        || !matches!(
            release.standing.as_known(),
            Some(ConnectorReleaseStanding::Published | ConnectorReleaseStanding::Deprecated)
        )
    {
        return Err(invalid("pinned ConnectorRelease does not match its reviewed release"));
    }
    let digest = release
        .definition_digest
        .as_option()
        .ok_or_else(|| invalid("ConnectorRelease has no definition digest"))?;
    if digest.algorithm != "sha256"
        || digest.value.len() != 32
        || Sha256::digest(&release.definition_bytes).as_slice() != digest.value.as_slice()
    {
        return Err(invalid("ConnectorRelease definition digest is invalid"));
    }
    let decoded = catalog_v1::ConnectorDefinition::decode_from_slice(&release.definition_bytes)
        .map_err(|_| invalid("ConnectorRelease definition bytes are invalid"))?;
    if release.definition.as_option() != Some(&decoded) {
        return Err(invalid("ConnectorRelease definition does not match its reviewed bytes"));
    }
    let definition = release
        .definition
        .as_option()
        .ok_or_else(|| invalid("ConnectorRelease has no definition"))?;
    if definition.identity_probe.as_option() != Some(expected_probe) {
        return Err(invalid("identity probe differs from the pinned release"));
    }
    let oauth = definition
        .oauth
        .as_option()
        .ok_or_else(|| invalid("release has no OAuth profile"))?;
    let reviewed = profiles
        .iter()
        .find(|profile| profile.matches_probe(expected_probe) && profile.matches_oauth(oauth, expected_issuer))
        .ok_or_else(|| invalid("release does not match a reviewed identity profile"))?;
    reviewed.request.url()?;
    Ok(reviewed)
}

impl ReviewedProfile {
    fn matches_probe(&self, probe: &catalog_v1::IdentityProbe) -> bool {
        let request_matches = match (&self.request, probe.request.as_ref()) {
            (ReviewedRequest::Graphql(expected), Some(catalog_v1::identity_probe::Request::GraphqlQuery(query))) => {
                self.account_pointer.starts_with("/data/")
                    && self.organization_pointer.starts_with("/data/")
                    && query
                        .host
                        .as_option()
                        .is_some_and(|host| host.host == expected.host && host.port == u32::from(expected.port))
                    && query.path == expected.path
                    && query.document == expected.document
            }
            (ReviewedRequest::HttpGet(expected), Some(catalog_v1::identity_probe::Request::HttpGet(get))) => {
                self.account_pointer.starts_with('/')
                    && self.organization_pointer.starts_with('/')
                    && get
                        .host
                        .as_option()
                        .is_some_and(|host| host.host == expected.host && host.port == u32::from(expected.port))
                    && get.path == expected.path
            }
            _ => false,
        };
        request_matches
            && self.account_pointer != self.organization_pointer
            && probe.subject_kind.as_known() == Some(ProviderSubjectKind::App)
            && probe.fields.len() == 2
            && probe.fields[0].attribute.as_known() == Some(catalog_v1::ProviderAccountAttribute::AccountId)
            && probe.fields[0].response_field == self.account_pointer
            && probe.fields[1].attribute.as_known() == Some(catalog_v1::ProviderAccountAttribute::OrganizationId)
            && probe.fields[1].response_field == self.organization_pointer
    }

    fn matches_oauth(&self, oauth: &catalog_v1::OAuthProfile, issuer: &Issuer) -> bool {
        let Some(catalog_v1::o_auth_profile::Endpoints::Declared(endpoints)) = oauth.endpoints.as_ref() else {
            return false;
        };
        let parameters = oauth
            .request_parameters
            .as_option()
            .map(|p| p.authorization.as_slice())
            .unwrap_or_default();
        issuer.value == self.issuer
            && endpoints.issuer.as_option() == Some(issuer)
            && endpoints.authorization_url.as_deref() == Some(self.authorization_url)
            && endpoints.exchange_url == self.exchange_url
            && endpoints.revocation_url.as_deref() == self.revocation_url
            && oauth.scope_separator.as_known()
                == Some(match self.scope_separator {
                    ScopeSeparator::Comma => catalog_v1::ScopeSeparator::Comma,
                    ScopeSeparator::Space => catalog_v1::ScopeSeparator::Space,
                })
            && oauth.scope_normalization.as_known() == Some(catalog_v1::ScopeNormalization::Exact)
            && oauth.scope_omission.as_known() == Some(catalog_v1::ScopeOmission::GrantEqualsRequest)
            && oauth
                .required_scopes
                .iter()
                .map(|s| s.value.as_str())
                .eq(self.required_scopes.iter().copied())
            && oauth.optional_scopes.is_empty()
            && parameters
                .iter()
                .map(|p| (p.key.as_str(), p.value.as_str()))
                .eq(self.authorization_parameters.iter().copied())
    }
}

pub(super) fn release_ref(release: &ConnectorRelease) -> Result<ConnectorReleaseRef, IdentityError> {
    Ok(ConnectorReleaseRef {
        release_id: release
            .release_id
            .as_option()
            .cloned()
            .ok_or_else(|| invalid("ConnectorRelease has no release id"))?
            .into(),
        definition_digest: release
            .definition_digest
            .as_option()
            .cloned()
            .ok_or_else(|| invalid("ConnectorRelease has no definition digest"))?
            .into(),
        resource_parent: release
            .resource_parent
            .as_option()
            .cloned()
            .ok_or_else(|| invalid("ConnectorRelease has no resource parent"))?
            .into(),
    })
}

fn invalid(message: &'static str) -> IdentityError {
    IdentityError::Invalid(message.to_owned())
}
