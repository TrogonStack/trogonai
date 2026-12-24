use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, ensure};
use bollard::Docker;
use bollard::models::MountPointTypeEnum;
use trogon_sandbox_contract::{
    CloneAuth, DispatchAttemptId, LeaseAttemptIdentity, LeaseRequest, TenantId, WorkerId, WorkspaceSource,
};
use trogon_sandbox_protocol::{AttemptLedger, AttemptPhase};
use trogon_sandbox_providers::BoundedDocker;
use trogon_sandbox_providers::{
    DOCKER_LABEL_ATTEMPT_ID, DOCKER_LABEL_LEASE_ID, DOCKER_LABEL_OWNER, DockerEngine, WORKSPACE_MOUNT_PATH,
    is_missing_container,
};
use trogon_sandbox_workspace_slots::{
    Commit, PoolConfig, RepositoryId, RepositoryRemote, Reservation, SHARED_OBJECTS_MOUNT_PATH, SlotError,
    SlotMountGuard, SlotPool,
};

mod journal;
use journal::{Binding, Containers, Journal, Record};

pub struct WorkspaceSlots {
    pool: SlotPool,
    repositories: BTreeMap<RepositoryId, RepositoryRemote>,
    tenant: TenantId,
    root: PathBuf,
    state_dir: PathBuf,
    daemon: String,
    owner: String,
    journal: Journal,
    holds: Mutex<HashMap<DispatchAttemptId, SlotMountGuard>>,
    shared_objects: bool,
}

impl WorkspaceSlots {
    pub async fn open(
        config: &Path,
        state_dir: &Path,
        tenant: TenantId,
        owner: String,
        worker: WorkerId,
        docker: &Docker,
    ) -> Result<Self> {
        let config: PoolConfig =
            serde_json::from_reader(File::open(config).context("open Docker workspace slot pool configuration")?)
                .context("read Docker workspace slot pool configuration")?;
        let root = config.root.clone();
        ensure!(
            root.to_str().is_some_and(|text| !text.contains(':')),
            "Docker workspace slot pool path must be UTF-8 and cannot contain a colon"
        );
        let state_dir = state_dir.canonicalize()?;
        let repositories = config.repositories.clone();
        let pool = SlotPool::open(config)?;
        let pool_identity = std::fs::metadata(&root)?;
        let daemon = daemon_id(docker).await?;
        let journal = Journal::open(
            &state_dir,
            Binding {
                owner: owner.clone(),
                worker,
                daemon: daemon.clone(),
                pool: root.clone(),
                pool_device: pool_identity.dev(),
                pool_inode: pool_identity.ino(),
                tenant: tenant.clone(),
            },
        )?;
        Ok(Self {
            pool,
            repositories,
            tenant,
            root,
            state_dir,
            daemon,
            owner,
            journal,
            holds: Mutex::new(HashMap::new()),
            shared_objects: false,
        })
    }

    pub fn with_shared_objects(mut self, enabled: bool) -> Self {
        self.shared_objects = enabled;
        self
    }

    pub(crate) fn check_external_mount(&self, source: &WorkspaceSource) -> Result<()> {
        let WorkspaceSource::HostMount { path, .. } = source else {
            return Ok(());
        };
        let path = Path::new(path)
            .canonicalize()
            .context("resolve Docker host workspace mount")?;
        ensure!(
            [&self.root, &self.state_dir]
                .iter()
                .all(|protected| !path.starts_with(protected) && !protected.starts_with(&path)),
            "Docker host workspace mounts must be disjoint from the managed slot pool and worker state"
        );
        Ok(())
    }

    pub(crate) async fn prepare(
        self: &Arc<Self>,
        request: &LeaseRequest,
        assignment: Option<&LeaseAttemptIdentity>,
        docker: &Docker,
    ) -> Result<Option<Reservation>> {
        let (
            Some(assignment),
            WorkspaceSource::Clone {
                url,
                sha,
                auth: CloneAuth::None(_),
                ..
            },
        ) = (assignment, request.spec.workspace())
        else {
            return Ok(None);
        };
        if request.tenant != self.tenant {
            return Ok(None);
        }
        let Ok(remote) = url.parse::<RepositoryRemote>() else {
            return Ok(None);
        };
        let Some((repo, _)) = self.repositories.iter().find(|(_, allowed)| **allowed == remote) else {
            return Ok(None);
        };
        let Ok(commit) = sha.parse::<Commit>() else {
            return Ok(None);
        };
        if self.shared_objects {
            let object_mount = Path::new(SHARED_OBJECTS_MOUNT_PATH);
            ensure!(
                request.spec.mounts().iter().all(|mount| {
                    let target = Path::new(mount.mount_path.as_str());
                    !target.starts_with(object_mount) && !object_mount.starts_with(target)
                }),
                "remote mount overlaps the shared Git object mount"
            );
        }
        self.confirm_daemon(docker).await?;
        let slots = self.clone();
        let assignment = assignment.clone();
        let tenant = request.tenant.clone();
        let repo = repo.clone();
        tokio::task::spawn_blocking(move || {
            let record = slots.journal.reserve(&assignment, &tenant, &repo, &commit)?;
            let reservation = if slots.shared_objects {
                slots
                    .pool
                    .acquire_clone_with_shared_objects(record.reservation, &repo, &commit)?
            } else {
                slots.pool.acquire_clone_with_id(record.reservation, &repo, &commit)?
            };
            if let Some(objects) = &reservation.shared_objects {
                ensure!(
                    objects.starts_with(slots.root.join("templates"))
                        && objects.canonicalize()? == *objects
                        && objects.is_dir(),
                    "shared Git object directory does not match the host pool"
                );
            }
            let guard = slots.pool.hold_for_mount(&reservation.path, reservation.id)?;
            slots
                .holds
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(assignment.target.attempt_id, guard);
            Ok(Some(reservation))
        })
        .await?
    }

    pub(crate) async fn record_launch(
        self: &Arc<Self>,
        docker: &Docker,
        assignment: &LeaseAttemptIdentity,
        tenant: &TenantId,
        reservation: &Reservation,
        workload: &str,
        sidecar: Option<&str>,
    ) -> Result<()> {
        let canonical_id = |id: &str| id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit());
        ensure!(
            canonical_id(workload) && sidecar.is_none_or(canonical_id),
            "Docker returned a noncanonical workspace container identity"
        );
        let inspected = docker.bounded_inspect_container(workload, None).await?;
        ensure!(
            inspected.id.as_deref() == Some(workload)
                && inspected.mounts.is_some_and(|mounts| {
                    let read_only_bind = |source: &Path, destination: &str| {
                        mounts.iter().any(|mount| {
                            mount.typ == Some(MountPointTypeEnum::BIND)
                                && mount.source.as_deref().map(Path::new) == Some(source)
                                && mount.destination.as_deref() == Some(destination)
                                && mount.rw == Some(false)
                        })
                    };
                    read_only_bind(&reservation.path, WORKSPACE_MOUNT_PATH)
                        && reservation
                            .shared_objects
                            .as_ref()
                            .is_none_or(|source| read_only_bind(source, SHARED_OBJECTS_MOUNT_PATH))
                }),
            "Docker did not verify the exact read-only workspace and object binds"
        );
        self.confirm_daemon(docker).await?;
        let slots = self.clone();
        let assignment = assignment.clone();
        let tenant = tenant.clone();
        let containers = Containers {
            workload: workload.to_owned(),
            sidecar: sidecar.map(str::to_owned),
        };
        tokio::task::spawn_blocking(move || slots.journal.record_containers(&assignment, &tenant, containers)).await?
    }

    pub(crate) async fn reconcile(
        self: &Arc<Self>,
        docker: &Docker,
        engine: &dyn DockerEngine,
        ledger: &AttemptLedger,
        after_startup_sweep: bool,
    ) -> Result<()> {
        let slots = self.clone();
        let records = tokio::task::spawn_blocking(move || slots.journal.records()).await??;
        if records.is_empty() {
            return Ok(());
        }
        self.confirm_daemon(docker).await?;
        for record in records {
            let Some(attempt) = ledger.authority_state(&record.identity).await? else {
                anyhow::bail!("Docker workspace reservation has no exact dispatch ledger record");
            };
            ensure!(
                attempt.tenant.as_ref() == Some(&record.tenant),
                "Docker workspace reservation has a different tenant than its dispatch"
            );
            if attempt.phase != AttemptPhase::Cleaned
                && !(after_startup_sweep && attempt.phase == AttemptPhase::CleanupRequested)
            {
                continue;
            }
            if !self.resources_absent(docker, engine, &record).await? {
                ensure!(
                    !after_startup_sweep,
                    "Docker workspace containers remain after the startup sweep"
                );
                continue;
            }
            self.confirm_daemon(docker).await?;
            let slots = self.clone();
            tokio::task::spawn_blocking(move || slots.retire(&record)).await??;
        }
        Ok(())
    }

    async fn resources_absent(&self, docker: &Docker, engine: &dyn DockerEngine, record: &Record) -> Result<bool> {
        let labels = [
            (DOCKER_LABEL_OWNER, self.owner.as_str()),
            (DOCKER_LABEL_LEASE_ID, record.identity.lease_id.as_str()),
            (DOCKER_LABEL_ATTEMPT_ID, record.identity.target.attempt_id.as_str()),
        ];
        if !engine.list_by_labels(&labels).await?.is_empty() {
            return Ok(false);
        }
        if let Some(containers) = &record.containers {
            for id in std::iter::once(containers.workload.as_str()).chain(containers.sidecar.as_deref()) {
                match docker.bounded_inspect_container(id, None).await {
                    Err(error) if is_missing_container(&error, id) => {}
                    Ok(_) => return Ok(false),
                    Err(error) => return Err(error.into()),
                }
            }
        }
        Ok(true)
    }

    fn retire(&self, record: &Record) -> Result<()> {
        let hold = self
            .holds
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&record.identity.target.attempt_id);
        drop(hold);
        match self.pool.release(record.reservation) {
            Ok(()) | Err(SlotError::ReservationNotFound) => self.journal.forget(record),
            Err(error) => Err(error.into()),
        }
    }

    async fn confirm_daemon(&self, docker: &Docker) -> Result<()> {
        ensure!(
            daemon_id(docker).await? == self.daemon,
            "Docker workspace slot daemon identity changed"
        );
        Ok(())
    }
}

async fn daemon_id(docker: &Docker) -> Result<String> {
    docker
        .bounded_info()
        .await?
        .id
        .filter(|id| !id.is_empty())
        .context("Docker daemon did not report an identity")
}

#[cfg(test)]
mod tests;
