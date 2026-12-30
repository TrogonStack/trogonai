//! Authenticated TLS NATS identity for one Session approval role.
//!
//! Operators supply an explicit `tls://host:port`, absolute credential or client certificate paths,
//! and optional absolute CA. This module never provisions JetStream history and
//! keeps reader connections separate from the publisher path.

mod constants;
#[cfg(test)]
mod tests;

use std::path::Path;

use trogon_model_access::provider_connection::validation::session::{
    ApprovalPermissions, ApprovalRole, AttemptApprovals,
};
use trogon_nats::constants::ENV_NATS_TLS_DISABLED;
use trogon_nats::{
    ClientCertificate, DottedNatsToken, Location, NatsAuth, NatsConfig, NatsTls, connect_once_with_inbox_prefix,
};
use trogon_secrets_client::TenantAccount;
use trogon_std::env::{ReadEnv, SystemEnv};
use url::Url;

use super::SessionApprovalError;
use constants::NATS_TIMEOUT;

/// Open attempt-approval history under one publisher identity.
///
/// Binds to the deployment-provisioned stream only. Connection and history
/// failures stay distinct from identity validation.
pub(super) async fn open_publisher(
    args: &super::Connection,
    tenant: &TenantAccount,
    role: ApprovalRole,
) -> Result<AttemptApprovals, SessionApprovalError> {
    require_publisher(role)?;
    open(args, tenant, role).await
}

pub(super) async fn open_reader(
    args: &super::Connection,
    tenant: &TenantAccount,
) -> Result<AttemptApprovals, SessionApprovalError> {
    open(args, tenant, ApprovalRole::ReadOnly).await
}

async fn open(
    args: &super::Connection,
    tenant: &TenantAccount,
    role: ApprovalRole,
) -> Result<AttemptApprovals, SessionApprovalError> {
    let identity = match (&args.creds, &args.client_cert, &args.client_key) {
        (Some(file), None, None) => Identity::Credentials(file),
        (None, Some(cert), Some(key)) => Identity::MutualTls { cert, key },
        _ => return Err(SessionApprovalError::InvalidIdentity),
    };
    let (config, inbox) = role_identity(&args.nats_url, identity, args.ca.as_deref(), tenant, role)?;
    trogon_provider_gateway::operator::validate_nats_security(&config)
        .map_err(|_| SessionApprovalError::InvalidIdentity)?;
    let client = connect_once_with_inbox_prefix(&config, config.auth.clone(), NATS_TIMEOUT, &inbox)
        .await
        .map_err(|_| SessionApprovalError::Connection)?;
    let js = async_nats::jetstream::new(client);
    AttemptApprovals::open(&js, tenant.clone())
        .await
        .map_err(|_| SessionApprovalError::History)
}

enum Identity<'a> {
    Credentials(&'a Path),
    MutualTls { cert: &'a Path, key: &'a Path },
}

fn role_identity(
    url: &str,
    identity: Identity<'_>,
    ca: Option<&Path>,
    tenant: &TenantAccount,
    role: ApprovalRole,
) -> Result<(NatsConfig, DottedNatsToken), SessionApprovalError> {
    refuse_ambient_tls_disabled()?;
    let server = broker_server(url)?;
    let file = |path: &Path| absolute_file(path).map(|p| Location::Path(p.to_path_buf()));
    let (auth, client_cert) = match identity {
        Identity::Credentials(path) => (NatsAuth::Credentials(file(path)?), None),
        Identity::MutualTls { cert, key } => (
            NatsAuth::None,
            Some(ClientCertificate {
                cert: file(cert)?,
                key: file(key)?,
            }),
        ),
    };
    let ca = match ca {
        Some(path) => Some(absolute_file(path)?),
        None => None,
    };
    let grants = ApprovalPermissions::for_role(tenant, role).map_err(|_| SessionApprovalError::InvalidIdentity)?;
    let inbox = DottedNatsToken::new(grants.inbox_prefix()).map_err(|_| SessionApprovalError::InvalidIdentity)?;
    let tls = NatsTls::Enabled {
        ca: ca.map(|path| Location::Path(path.to_path_buf())),
        client_cert,
    };
    Ok((NatsConfig::new(vec![server], auth).with_tls(tls), inbox))
}

fn require_publisher(role: ApprovalRole) -> Result<(), SessionApprovalError> {
    match role {
        ApprovalRole::Launch
        | ApprovalRole::Primary
        | ApprovalRole::Source
        | ApprovalRole::Turn
        | ApprovalRole::Scheduler
        | ApprovalRole::ExitObserver => Ok(()),
        ApprovalRole::ReadOnly => Err(SessionApprovalError::InvalidIdentity),
    }
}

fn refuse_ambient_tls_disabled() -> Result<(), SessionApprovalError> {
    refuse_tls_disabled_value(SystemEnv.var_os(ENV_NATS_TLS_DISABLED).as_deref())
}

fn refuse_tls_disabled_value(value: Option<&std::ffi::OsStr>) -> Result<(), SessionApprovalError> {
    match value {
        Some(value) if !value.is_empty() => Err(SessionApprovalError::InvalidIdentity),
        _ => Ok(()),
    }
}

fn broker_server(raw: &str) -> Result<String, SessionApprovalError> {
    if raw.is_empty() || raw.contains(',') {
        return Err(SessionApprovalError::InvalidIdentity);
    }
    let parsed = Url::parse(raw).map_err(|_| SessionApprovalError::InvalidIdentity)?;
    if parsed.scheme() != "tls"
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || !(parsed.path().is_empty() || parsed.path() == "/")
        || parsed.cannot_be_a_base()
    {
        return Err(SessionApprovalError::InvalidIdentity);
    }
    let host = parsed.host().ok_or(SessionApprovalError::InvalidIdentity)?;
    let port = parsed.port().ok_or(SessionApprovalError::InvalidIdentity)?;
    let server = format!("tls://{host}:{port}");
    if port == 0 || raw != server {
        return Err(SessionApprovalError::InvalidIdentity);
    }
    Ok(server)
}

fn absolute_file(path: &Path) -> Result<&Path, SessionApprovalError> {
    if path.as_os_str().is_empty() || !path.is_absolute() {
        return Err(SessionApprovalError::InvalidIdentity);
    }
    Ok(path)
}
