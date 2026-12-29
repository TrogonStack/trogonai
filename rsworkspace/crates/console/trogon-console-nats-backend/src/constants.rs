use std::time::Duration;

pub(crate) const SERVICE: &str = "NatsAdministrationService";
pub(crate) const METHOD: &str = "GetEnvironmentInventory";
pub(crate) const MAX_ACCESS_BYTES: u64 = 1024 * 1024;
pub(crate) const MAX_ITEMS: usize = 256;
pub(crate) const MAX_MONITORING_BYTES: usize = 1024 * 1024;
pub(crate) const MONITORING_TIMEOUT: Duration = Duration::from_secs(2);
pub(crate) const ACCOUNT_DETAIL_DEADLINE: Duration = Duration::from_secs(3);
pub(crate) const ACCOUNT_DETAIL_CONCURRENCY: usize = 16;
pub(crate) const INVENTORY_DEADLINE: Duration = Duration::from_secs(8);

pub(crate) const NATS_ADMINISTRATION_RPC: &str = "trogonai.nats.administration.v1alpha1.NatsAdministrationService";
pub(crate) const NATS_ADMINISTRATION_METHOD: &str = "GetEnvironmentInventory";
pub(crate) const NATS_TIMEOUT: Duration = Duration::from_secs(15);
pub(crate) const MAX_REQUEST_BYTES: usize = 64 * 1024;

pub(crate) const AUDIT_WRITER_PREFIX: &str = "nats-administration-";
pub(crate) const AUDIT_COMPONENT: &str = "nats_administration";
pub(crate) const AUDIT_TENANT: &str = "platform";
pub(crate) const AUDIT_PROJECT: &str = "nats_administration";
