//! Offline export of tenant-scoped handoff journal JetStream shapes.
//!
//! Operators print a protected stream config or one holder's role grants. This
//! command never opens NATS, reads credentials, invents keys, or mutates a
//! deployment.

mod constants;

#[cfg(test)]
mod tests;

use std::io::Write;
use std::time::Duration;

use async_nats::jetstream::stream::{Config, DiscardPolicy, PersistenceMode, RetentionPolicy, StorageType};
use serde::Serialize;
use trogon_credential_domain::RuntimeServiceId;
use trogon_model_access::provider_connection::validation::session::{
    PRIMARY_COMPLETIONS_STREAM, SENDER_RECOVERY_STREAM, primary_completion_subjects, sender_recovery_subjects,
};
use trogon_nats::MAX_SUBJECT_BYTES;
use trogon_provider_gateway::handoff_journal_config::HandoffJournalHolder;
use trogon_secrets_client::{
    JournalLeaseOperation, JournalLeaseStore, RuntimeService, TenantAccount, journal_lease_inbox_prefix,
    journal_lease_subject,
};

use constants::{
    INVALIDATION_STREAM, JOURNAL_STREAM_REPLICAS, MONITOR_INBOX_PREFIX, RECIPIENT_STORAGE_INBOX_PREFIX,
    RECOVERY_STORAGE_INBOX_PREFIX, SENDER_STORAGE_INBOX_PREFIX,
};

/// Why offline handoff journal export refused to print a shape.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ExportError {
    #[error("invalid tenant account")]
    InvalidTenant,
    #[error("lease grants require --service")]
    MissingService,
    #[error("--service is only valid for lease grants")]
    UnexpectedService,
    #[error("invalid runtime service id")]
    InvalidService,
    #[error("journal subject exceeds the broker limit")]
    SubjectTooLong,
    #[error("could not encode handoff journal configuration")]
    Encode(#[source] serde_json::Error),
    #[error("could not write handoff journal configuration")]
    Write(#[source] std::io::Error),
}

/// Offline operator export for one tenant's protected journal stream or grants.
#[derive(clap::Args, Debug)]
pub(crate) struct Args {
    /// Tenant NATS account public key.
    #[arg(long)]
    tenant: String,
    #[command(subcommand)]
    command: Command,
}

#[derive(Clone, Debug, clap::Subcommand)]
enum Command {
    /// JetStream stream JSON compatible with `nats stream add --config`.
    Stream {
        /// Primary completions or sender-recovery protected store.
        #[arg(long, value_enum)]
        store: StoreKind,
    },
    /// Publish/subscribe allow lists and custom inbox prefix for one role.
    Grants {
        /// Independent journal holder identity.
        #[arg(long, value_enum)]
        holder: HolderKind,
        /// Monitor, protected storage, or lease workload role.
        #[arg(long, value_enum)]
        role: RoleKind,
        /// Runtime service id. Required only for lease grants.
        #[arg(long, required_if_eq("role", "lease"))]
        service: Option<String>,
    },
}

#[derive(Clone, Copy, Debug, clap::ValueEnum, PartialEq, Eq)]
enum StoreKind {
    Primary,
    Recovery,
}

#[derive(Clone, Copy, Debug, clap::ValueEnum, PartialEq, Eq)]
enum HolderKind {
    Sender,
    Recipient,
    Recovery,
}

#[derive(Clone, Copy, Debug, clap::ValueEnum, PartialEq, Eq)]
enum RoleKind {
    Monitor,
    Storage,
    Lease,
}

/// Print JSON for `args` to stdout. Fail closed on invalid tenant or lease inputs.
pub(crate) fn run(args: Args) -> Result<(), ExportError> {
    let json = render(&args)?;
    let mut stdout = std::io::stdout().lock();
    stdout
        .write_all(&json)
        .and_then(|()| stdout.write_all(b"\n"))
        .map_err(ExportError::Write)
}

fn render(args: &Args) -> Result<Vec<u8>, ExportError> {
    let tenant = TenantAccount::parse(&args.tenant).map_err(|_| ExportError::InvalidTenant)?;
    match &args.command {
        Command::Stream { store } => serde_json::to_vec(&stream_config(&tenant, *store)).map_err(ExportError::Encode),
        Command::Grants { holder, role, service } => {
            let grants = role_grants(&tenant, *holder, *role, service.as_deref())?;
            serde_json::to_vec(&grants).map_err(ExportError::Encode)
        }
    }
}

fn stream_config(tenant: &TenantAccount, store: StoreKind) -> Config {
    let (name, subjects) = match store {
        StoreKind::Primary => (PRIMARY_COMPLETIONS_STREAM, primary_completion_subjects(tenant)),
        StoreKind::Recovery => (SENDER_RECOVERY_STREAM, sender_recovery_subjects(tenant)),
    };
    Config {
        name: name.into(),
        subjects: vec![subjects],
        storage: StorageType::File,
        persist_mode: Some(PersistenceMode::Default),
        retention: RetentionPolicy::Limits,
        discard: DiscardPolicy::New,
        max_age: Duration::ZERO,
        deny_delete: true,
        deny_purge: true,
        allow_rollup: false,
        allow_atomic_publish: true,
        no_ack: false,
        sealed: false,
        allow_message_ttl: false,
        allow_message_counter: false,
        num_replicas: JOURNAL_STREAM_REPLICAS,
        ..Default::default()
    }
}

#[derive(Serialize)]
struct Grants {
    publish_allow: Vec<String>,
    subscribe_allow: Vec<String>,
    custom_inbox_prefix: String,
}

fn role_grants(
    tenant: &TenantAccount,
    holder: HolderKind,
    role: RoleKind,
    service: Option<&str>,
) -> Result<Grants, ExportError> {
    if role != RoleKind::Lease && service.is_some() {
        return Err(ExportError::UnexpectedService);
    }
    match role {
        RoleKind::Monitor => monitor_grants(),
        RoleKind::Storage => storage_grants(tenant, holder),
        RoleKind::Lease => {
            let service = service.ok_or(ExportError::MissingService)?;
            lease_grants(tenant, holder, service)
        }
    }
}

fn monitor_grants() -> Result<Grants, ExportError> {
    let publish_allow = vec![
        format!("$JS.API.STREAM.INFO.{INVALIDATION_STREAM}"),
        format!("$JS.API.STREAM.MSG.GET.{INVALIDATION_STREAM}"),
        format!("$JS.API.CONSUMER.CREATE.{INVALIDATION_STREAM}"),
        format!("$JS.FC.{INVALIDATION_STREAM}.>"),
    ];
    let subscribe_allow = vec![format!("{MONITOR_INBOX_PREFIX}.>")];
    finish_grants(publish_allow, subscribe_allow, MONITOR_INBOX_PREFIX.to_owned())
}

fn storage_grants(tenant: &TenantAccount, holder: HolderKind) -> Result<Grants, ExportError> {
    let (stream, subjects, inbox) = match holder {
        HolderKind::Sender => (
            PRIMARY_COMPLETIONS_STREAM,
            primary_completion_subjects(tenant),
            SENDER_STORAGE_INBOX_PREFIX,
        ),
        HolderKind::Recipient => (
            PRIMARY_COMPLETIONS_STREAM,
            primary_completion_subjects(tenant),
            RECIPIENT_STORAGE_INBOX_PREFIX,
        ),
        HolderKind::Recovery => (
            SENDER_RECOVERY_STREAM,
            sender_recovery_subjects(tenant),
            RECOVERY_STORAGE_INBOX_PREFIX,
        ),
    };
    let publish_allow = vec![
        format!("$JS.API.STREAM.INFO.{stream}"),
        format!("$JS.API.STREAM.MSG.GET.{stream}"),
        subjects,
    ];
    let subscribe_allow = vec![format!("{inbox}.>")];
    finish_grants(publish_allow, subscribe_allow, inbox.to_owned())
}

fn lease_grants(tenant: &TenantAccount, holder: HolderKind, service: &str) -> Result<Grants, ExportError> {
    let service_id = RuntimeServiceId::new(service).map_err(|_| ExportError::InvalidService)?;
    let runtime_service = RuntimeService::new(&service_id).map_err(|_| ExportError::InvalidService)?;
    let store = holder.store();
    let publish_allow = vec![
        journal_lease_subject(tenant, &runtime_service, store, JournalLeaseOperation::Seal),
        journal_lease_subject(tenant, &runtime_service, store, JournalLeaseOperation::Open),
    ];
    let inbox = journal_lease_inbox_prefix(tenant, &runtime_service, store).map_err(|_| ExportError::SubjectTooLong)?;
    let custom_inbox_prefix = inbox.as_str().to_owned();
    let subscribe_allow = vec![format!("{custom_inbox_prefix}.>")];
    finish_grants(publish_allow, subscribe_allow, custom_inbox_prefix)
}

fn finish_grants(
    publish_allow: Vec<String>,
    subscribe_allow: Vec<String>,
    custom_inbox_prefix: String,
) -> Result<Grants, ExportError> {
    for subject in publish_allow
        .iter()
        .chain(subscribe_allow.iter())
        .chain(std::iter::once(&custom_inbox_prefix))
    {
        if subject.len() > MAX_SUBJECT_BYTES {
            return Err(ExportError::SubjectTooLong);
        }
    }
    Ok(Grants {
        publish_allow,
        subscribe_allow,
        custom_inbox_prefix,
    })
}

impl HolderKind {
    /// Use the same store as the journal connection.
    /// Recovery stays on sender recoveries; sender and recipient share primary.
    const fn store(self) -> JournalLeaseStore {
        match self {
            Self::Sender => HandoffJournalHolder::Sender,
            Self::Recipient => HandoffJournalHolder::Recipient,
            Self::Recovery => HandoffJournalHolder::Recovery,
        }
        .store()
    }
}
