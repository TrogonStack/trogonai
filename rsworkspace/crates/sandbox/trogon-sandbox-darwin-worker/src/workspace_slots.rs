use std::fs::File;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use trogon_sandbox_contract::{LeaseRequest, TenantId, WorkspaceSource};
use trogon_sandbox_darwin_runtime::DarwinRuntime;
use trogon_sandbox_workspace_slots::{PoolConfig, ReservationId, SlotMountGuard, SlotPool};

pub struct WorkspaceSlots {
    pool: Arc<SlotPool>,
    tenant: TenantId,
}

impl WorkspaceSlots {
    pub fn open(config: &Path, tenant: TenantId, runtime: &DarwinRuntime) -> Result<Self> {
        let config = File::open(config).context("open workspace slot pool configuration")?;
        let config: PoolConfig = serde_json::from_reader(config).context("read workspace slot pool configuration")?;
        let root = config.root.clone();
        let pool = SlotPool::open(config)?;
        runtime.verify_workspace_pool(&tenant, &root, &pool.granted_directories())?;
        Ok(Self {
            pool: Arc::new(pool),
            tenant,
        })
    }

    pub async fn hold(&self, request: &LeaseRequest) -> Result<Option<SlotMountGuard>> {
        let WorkspaceSource::HostMount { path, .. } = request.spec.workspace() else {
            return Ok(None);
        };
        let path = Path::new(path);
        if !self.pool.manages_path(path) {
            return Ok(None);
        }
        ensure!(request.tenant == self.tenant, "workspace slot tenant does not match");
        let id: ReservationId = request
            .idempotency_key
            .as_str()
            .parse()
            .context("workspace slot requires a reservation ID as the lease request key")?;
        let path = path.to_owned();
        let pool = self.pool.clone();
        let guard = tokio::task::spawn_blocking(move || pool.hold_for_mount(&path, id)).await??;
        Ok(Some(guard))
    }
}
