use buffa::Message as _;
use sha2::{Digest as _, Sha256};
use trogonai_proto::connections::catalog::state::v1alpha1::ConnectorRelease;
use trogonai_proto::connections::catalog::v1alpha1 as catalog_v1;
use trogonai_proto::connections::catalog::v1alpha1::ConnectorReleaseStanding;
use trogonai_proto::connections::types::v1alpha1::{ConnectorReleaseRef, Issuer, ProviderSubjectKind};

use trogon_connector_control::authorization_attempts::IdentityError;

pub const LINEAR_ISSUER: &str = "https://linear.app";
pub const LINEAR_GRAPHQL_HOST: &str = "api.linear.app";
pub const LINEAR_GRAPHQL_PORT: u16 = 443;
pub const LINEAR_GRAPHQL_PATH: &str = "/graphql";
pub const LINEAR_IDENTITY_QUERY: &str = "query ConnectorIdentity { viewer { id organization { id } } }";
pub const LINEAR_ACCOUNT_ID_POINTER: &str = "/data/viewer/id";
pub const LINEAR_ORGANIZATION_ID_POINTER: &str = "/data/viewer/organization/id";

const LINEAR_AUTHORIZATION_URL: &str = "https://linear.app/oauth/authorize";
const LINEAR_EXCHANGE_URL: &str = "https://api.linear.app/oauth/token";
const LINEAR_REVOCATION_URL: &str = "https://api.linear.app/oauth/revoke";

/// The only provider request this executor may issue.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LinearIdentityQuery {
    pub host: &'static str,
    pub port: u16,
    pub path: &'static str,
    pub document: &'static str,
}

pub const REVIEWED_LINEAR_IDENTITY_QUERY: LinearIdentityQuery = LinearIdentityQuery {
    host: LINEAR_GRAPHQL_HOST,
    port: LINEAR_GRAPHQL_PORT,
    path: LINEAR_GRAPHQL_PATH,
    document: LINEAR_IDENTITY_QUERY,
};

pub(super) fn validate_release(
    release: &ConnectorRelease,
    expected_release: &ConnectorReleaseRef,
    expected_probe: &catalog_v1::IdentityProbe,
    expected_issuer: &Issuer,
) -> Result<(), IdentityError> {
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
    validate_linear_probe(expected_probe)?;
    validate_linear_oauth(definition, expected_issuer)
}

fn validate_linear_probe(probe: &catalog_v1::IdentityProbe) -> Result<(), IdentityError> {
    if probe.subject_kind.as_known() != Some(ProviderSubjectKind::App)
        || probe.fields.len() != 2
        || probe.fields[0].attribute.as_known() != Some(catalog_v1::ProviderAccountAttribute::AccountId)
        || probe.fields[0].response_field != LINEAR_ACCOUNT_ID_POINTER
        || probe.fields[1].attribute.as_known() != Some(catalog_v1::ProviderAccountAttribute::OrganizationId)
        || probe.fields[1].response_field != LINEAR_ORGANIZATION_ID_POINTER
    {
        return Err(invalid("identity probe is not the reviewed Linear account profile"));
    }
    match probe.request.as_ref() {
        Some(catalog_v1::identity_probe::Request::GraphqlQuery(query))
            if query.host.as_option()
                == Some(&trogonai_proto::policy::egress_permissions::v1alpha1::EgressHost {
                    host: LINEAR_GRAPHQL_HOST.to_owned(),
                    port: u32::from(LINEAR_GRAPHQL_PORT),
                })
                && query.path == LINEAR_GRAPHQL_PATH
                && query.document == LINEAR_IDENTITY_QUERY =>
        {
            Ok(())
        }
        _ => Err(invalid(
            "identity probe does not use the reviewed Linear GraphQL endpoint",
        )),
    }
}

fn validate_linear_oauth(
    definition: &catalog_v1::ConnectorDefinition,
    expected_issuer: &Issuer,
) -> Result<(), IdentityError> {
    if expected_issuer.value != LINEAR_ISSUER {
        return Err(invalid("attempt issuer is not the reviewed Linear issuer"));
    }
    let oauth = definition
        .oauth
        .as_option()
        .ok_or_else(|| invalid("Linear release has no OAuth profile"))?;
    let endpoints = match oauth.endpoints.as_ref() {
        Some(catalog_v1::o_auth_profile::Endpoints::Declared(endpoints)) => endpoints,
        _ => return Err(invalid("Linear release has no declared endpoints")),
    };
    if endpoints.issuer.as_option() != Some(expected_issuer)
        || endpoints.authorization_url.as_deref() != Some(LINEAR_AUTHORIZATION_URL)
        || endpoints.exchange_url != LINEAR_EXCHANGE_URL
        || endpoints.revocation_url.as_deref() != Some(LINEAR_REVOCATION_URL)
        || oauth.scope_separator.as_known() != Some(catalog_v1::ScopeSeparator::Comma)
        || oauth.scope_normalization.as_known() != Some(catalog_v1::ScopeNormalization::Exact)
        || oauth.scope_omission.as_known() != Some(catalog_v1::ScopeOmission::GrantEqualsRequest)
        || oauth.required_scopes.len() != 1
        || oauth.required_scopes[0].value != "read"
        || !oauth.optional_scopes.is_empty()
        || oauth.request_parameters.as_option().is_none_or(|parameters| {
            parameters.authorization.len() != 1
                || parameters.authorization[0].key != "actor"
                || parameters.authorization[0].value != "app"
        })
    {
        return Err(invalid("Linear release does not match the reviewed OAuth profile"));
    }
    Ok(())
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
