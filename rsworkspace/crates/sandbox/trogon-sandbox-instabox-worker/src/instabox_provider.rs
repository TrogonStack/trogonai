use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::path::Path;
use std::sync::Arc;

use tokio::sync::Mutex;
use trogon_sandbox_contract::{
    LeaseAttemptIdentity, LeaseId, ProviderCapabilityProfile, ProviderKind, ProviderLease, SandboxId, WorkerId,
};
use trogon_sandbox_protocol::{AttemptLedger, subjects};

use crate::constants::{LEDGER_FILE, OWNER_FILE, STATE_LOCK_FILE};
use crate::lease_record::LeaseRecord;
use crate::{AdvertisedCapacity, InstaboxApi, InstaboxConfig, InstaboxProviderError, MachineId};

/// Leases InstaBox machines, one per sandbox, and keeps them recoverable across restarts.
pub struct InstaboxProvider {
    pub(crate) api: InstaboxApi,
    pub(crate) config: InstaboxConfig,
    pub(crate) owner: String,
    pub(crate) active: Mutex<HashMap<LeaseId, LeaseRecord>>,
    pub(crate) allocation: Mutex<()>,
    pub(crate) refused: Mutex<HashSet<String>>,
    pub(crate) ledger: Arc<AttemptLedger>,
    _state_lock: File,
}

fn read_owner(state_dir: &Path) -> Result<String, InstaboxProviderError> {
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

impl InstaboxProvider {
    /// Takes the state directory, learns this worker's identity from it, and opens its dispatch ledger.
    pub fn new(api: InstaboxApi, config: InstaboxConfig) -> Result<Self, InstaboxProviderError> {
        std::fs::create_dir_all(&config.state_dir)?;
        #[cfg(unix)]
        std::fs::set_permissions(&config.state_dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
        let state_lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(config.state_dir.join(STATE_LOCK_FILE))?;
        state_lock.try_lock().map_err(|error| match error {
            std::fs::TryLockError::WouldBlock => InstaboxProviderError::StateLocked,
            std::fs::TryLockError::Error(error) => InstaboxProviderError::State(error),
        })?;
        let owner = read_owner(&config.state_dir)?;
        let worker_id = WorkerId::new(format!("instabox-{owner}"))?;
        let ledger = Arc::new(AttemptLedger::open(
            config.state_dir.join(LEDGER_FILE),
            ProviderKind::Instabox,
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

    pub fn config(&self) -> &InstaboxConfig {
        &self.config
    }

    pub fn api(&self) -> &InstaboxApi {
        &self.api
    }

    /// The durable record of dispatch attempts this worker answers to.
    pub fn dispatch_ledger(&self) -> &Arc<AttemptLedger> {
        &self.ledger
    }

    /// The capabilities this worker offers.
    pub fn profile(&self) -> ProviderCapabilityProfile {
        crate::profile::capability_profile(&self.config)
    }

    /// The lease counts a heartbeat advertises.
    pub async fn advertised_capacity(&self) -> AdvertisedCapacity {
        let max_concurrent_leases = self.config.max_concurrent_leases();
        let current_leases = u32::try_from(self.current_leases().await).unwrap_or(u32::MAX);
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

    pub(crate) async fn record(&self, id: &LeaseId) -> Result<LeaseRecord, InstaboxProviderError> {
        self.active
            .lock()
            .await
            .get(id)
            .cloned()
            .ok_or(InstaboxProviderError::NotHeld)
    }

    pub(crate) fn receipt(machine: &MachineId, lease: &LeaseId) -> Result<ProviderLease, InstaboxProviderError> {
        Ok(ProviderLease {
            sandbox_id: SandboxId::new(machine.as_str())?,
            evidence_subject: subjects::evidence_subject(lease),
            worker_id: None,
            attempt_id: None,
            epoch: None,
        })
    }

    pub(crate) async fn refuse(
        &self,
        identity: Option<&LeaseAttemptIdentity>,
        error: impl Into<InstaboxProviderError>,
    ) -> InstaboxProviderError {
        if let Some(identity) = identity {
            self.refused
                .lock()
                .await
                .insert(identity.target.attempt_id.as_str().to_owned());
        }
        error.into()
    }
}
