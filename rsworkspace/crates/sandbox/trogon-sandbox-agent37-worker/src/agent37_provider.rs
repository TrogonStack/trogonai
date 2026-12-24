use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::sync::Arc;

use tokio::sync::Mutex;
use trogon_sandbox_contract::{LeaseId, ProviderCapabilityProfile, ProviderKind, ProviderLease, SandboxId, WorkerId};
use trogon_sandbox_protocol::{AttemptLedger, subjects};

use crate::constants::{LEDGER_FILE, OWNER_FILE, STATE_LOCK_FILE};
use crate::{
    AdvertisedCapacity, Agent37Api, Agent37ApiError, Agent37Config, Agent37ProviderError, InstanceId, profile,
};

/// What the worker remembers about one held lease.
#[derive(Clone)]
pub(crate) struct LeaseRecord {
    pub(crate) instance: InstanceId,
    pub(crate) cwd: String,
    pub(crate) env: BTreeMap<String, String>,
    pub(crate) public_urls: BTreeMap<u16, String>,
}

/// Leases Agent37 instances, one per sandbox, and keeps them recoverable across restarts.
pub struct Agent37Provider {
    pub(crate) api: Agent37Api,
    pub(crate) config: Agent37Config,
    pub(crate) owner: String,
    pub(crate) active: Mutex<HashMap<LeaseId, LeaseRecord>>,
    pub(crate) allocation: Mutex<()>,
    pub(crate) refused: Mutex<HashSet<String>>,
    pub(crate) ledger: Arc<AttemptLedger>,
    _state_lock: File,
}

fn read_owner(state_dir: &std::path::Path) -> Result<String, Agent37ProviderError> {
    let path = state_dir.join(OWNER_FILE);
    let owner = match std::fs::read_to_string(&path) {
        Ok(owner) => owner,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let owner = uuid::Uuid::new_v4().to_string();
            std::fs::write(&path, &owner)?;
            owner
        }
        Err(error) => return Err(error.into()),
    };
    uuid::Uuid::parse_str(&owner)?;
    Ok(owner)
}

impl Agent37Provider {
    /// Takes the state directory, learns this worker's identity from it, and opens its dispatch ledger.
    pub fn new(api: Agent37Api, config: Agent37Config) -> Result<Self, Agent37ProviderError> {
        std::fs::create_dir_all(&config.state_dir)?;
        #[cfg(unix)]
        std::fs::set_permissions(&config.state_dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
        let state_lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(config.state_dir.join(STATE_LOCK_FILE))?;
        state_lock.try_lock().map_err(|_| Agent37ProviderError::StateLocked)?;
        let owner = read_owner(&config.state_dir)?;
        let worker_id = WorkerId::new(format!("agent37-{owner}"))?;
        let ledger = Arc::new(AttemptLedger::open(
            config.state_dir.join(LEDGER_FILE),
            ProviderKind::Agent37,
            Some(worker_id),
        )?);
        Ok(Self {
            api,
            config,
            owner,
            active: Mutex::new(HashMap::new()),
            allocation: Mutex::new(()),
            refused: Mutex::new(HashSet::new()),
            ledger,
            _state_lock: state_lock,
        })
    }

    pub fn config(&self) -> &Agent37Config {
        &self.config
    }

    pub fn api(&self) -> &Agent37Api {
        &self.api
    }

    /// The durable record of dispatch attempts this worker answers to.
    pub fn dispatch_ledger(&self) -> &Arc<AttemptLedger> {
        &self.ledger
    }

    /// Whether Agent37 has refused this worker for want of funds, so it cannot take leases.
    pub fn is_unfunded(&self) -> bool {
        self.api.is_unfunded()
    }

    /// Turns away a lease while the wallet is unfunded, before anything is created.
    pub(crate) fn ensure_funded(&self) -> Result<(), Agent37ProviderError> {
        if self.is_unfunded() {
            return Err(Agent37ApiError::InsufficientBalance.into());
        }
        Ok(())
    }

    /// The lease counts a heartbeat advertises. While the wallet is unfunded this first asks Agent37 whether it
    /// is funded again, and while it is not, the worker reports itself full so no lease is routed to it.
    pub async fn advertised_capacity(&self) -> AdvertisedCapacity {
        if self.is_unfunded() {
            let _ = self.api.refresh_funding().await;
        }
        let max_concurrent_leases = u32::try_from(self.config.max_leases()).unwrap_or(u32::MAX);
        let current_leases = if self.is_unfunded() {
            max_concurrent_leases
        } else {
            u32::try_from(self.current_leases().await).unwrap_or(u32::MAX)
        };
        AdvertisedCapacity {
            max_concurrent_leases,
            current_leases,
        }
    }

    pub async fn current_leases(&self) -> usize {
        self.active.lock().await.len()
    }

    pub async fn holds_lease(&self, id: &LeaseId) -> bool {
        self.active.lock().await.contains_key(id)
    }

    pub(crate) async fn record(&self, id: &LeaseId) -> Result<LeaseRecord, Agent37ProviderError> {
        self.active
            .lock()
            .await
            .get(id)
            .cloned()
            .ok_or(Agent37ProviderError::NotHeld)
    }

    pub(crate) fn receipt(instance: &InstanceId, lease: &LeaseId) -> Result<ProviderLease, Agent37ProviderError> {
        Ok(ProviderLease {
            sandbox_id: SandboxId::new(instance.as_str())?,
            evidence_subject: subjects::evidence_subject(lease),
            worker_id: None,
            attempt_id: None,
            epoch: None,
        })
    }

    /// The capabilities this worker offers.
    pub fn profile(&self) -> ProviderCapabilityProfile {
        profile::capability_profile(&self.config)
    }
}
