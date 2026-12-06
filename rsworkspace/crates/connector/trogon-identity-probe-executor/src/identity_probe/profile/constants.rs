use super::LinearIdentityQuery;

pub const LINEAR_ISSUER: &str = "https://linear.app";
pub const LINEAR_GRAPHQL_HOST: &str = "api.linear.app";
pub const LINEAR_GRAPHQL_PORT: u16 = 443;
pub const LINEAR_GRAPHQL_PATH: &str = "/graphql";
pub const LINEAR_IDENTITY_QUERY: &str = "query ConnectorIdentity { viewer { id organization { id } } }";
pub const LINEAR_ACCOUNT_ID_POINTER: &str = "/data/viewer/id";
pub const LINEAR_ORGANIZATION_ID_POINTER: &str = "/data/viewer/organization/id";

pub(super) const LINEAR_AUTHORIZATION_URL: &str = "https://linear.app/oauth/authorize";
pub(super) const LINEAR_EXCHANGE_URL: &str = "https://api.linear.app/oauth/token";
pub(super) const LINEAR_REVOCATION_URL: &str = "https://api.linear.app/oauth/revoke";

pub const REVIEWED_LINEAR_IDENTITY_QUERY: LinearIdentityQuery = LinearIdentityQuery {
    host: LINEAR_GRAPHQL_HOST,
    port: LINEAR_GRAPHQL_PORT,
    path: LINEAR_GRAPHQL_PATH,
    document: LINEAR_IDENTITY_QUERY,
};
