use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use trogon_sandbox_protocol::{LifecycleEmitter, run_phase};

use crate::docker::constants::{DOCKER_LABEL_ATTEMPT_ID, DOCKER_LABEL_LEASE_ID, DOCKER_LABEL_OWNER, DOCKER_LABEL_ROLE};
use crate::{BollardEngine, ContainerHardening, DockerEngine, DockerError, VaultBindingSidecarConfig};
use trogon_sandbox_contract::{DispatchAttemptId, SandboxPhase};

/// Runs sandboxes as containers on the local Docker daemon.
pub struct LocalDockerProvider {
    pub(crate) engine: Arc<dyn DockerEngine>,
    pub(crate) lifecycle: Option<Arc<dyn LifecycleEmitter>>,
    pub(crate) egress_proxy_image: String,
    pub(crate) violation_nats_url: Option<String>,
    pub(crate) vault_binding: Option<VaultBindingSidecarConfig>,
    pub(crate) upstream_ca_file: Option<PathBuf>,
    pub(crate) hardening: ContainerHardening,
    pub(crate) default_user: Option<String>,
    pub(crate) owner: Option<String>,
    pub(crate) attempt: Option<DispatchAttemptId>,
}

impl LocalDockerProvider {
    pub fn new(engine: Arc<dyn DockerEngine>, egress_proxy_image: String) -> Self {
        Self {
            engine,
            lifecycle: None,
            egress_proxy_image,
            violation_nats_url: None,
            vault_binding: None,
            upstream_ca_file: None,
            hardening: ContainerHardening::default(),
            default_user: None,
            owner: None,
            attempt: None,
        }
    }

    /// Labels every container this provider creates with `owner`, so a restarted
    /// worker with the same owner can find and remove what the last run left behind.
    pub fn with_owner(mut self, owner: impl Into<String>) -> Self {
        self.owner = Some(owner.into());
        self
    }

    /// The owner this provider labels its containers with, if [`Self::with_owner`] set one.
    pub fn owner(&self) -> Option<&str> {
        self.owner.as_deref()
    }

    /// Labels the containers this provider launches with the targeted dispatch attempt they serve, so a cleanup
    /// that never learned their ids can find exactly that attempt's containers.
    pub fn with_attempt(mut self, attempt: Option<DispatchAttemptId>) -> Self {
        self.attempt = attempt;
        self
    }

    /// Labels for a container this provider creates; empty until [`Self::with_owner`] is set.
    pub fn owner_labels(
        &self,
        role: &str,
        lease_id: Option<&str>,
        attempt_id: Option<&str>,
    ) -> BTreeMap<String, String> {
        let Some(owner) = self.owner.as_ref() else {
            return BTreeMap::new();
        };
        let mut labels = BTreeMap::from([
            (DOCKER_LABEL_OWNER.to_string(), owner.clone()),
            (DOCKER_LABEL_ROLE.to_string(), role.to_string()),
        ]);
        if let Some(lease_id) = lease_id {
            labels.insert(DOCKER_LABEL_LEASE_ID.to_string(), lease_id.to_string());
        }
        if let Some(attempt_id) = attempt_id {
            labels.insert(DOCKER_LABEL_ATTEMPT_ID.to_string(), attempt_id.to_string());
        }
        labels
    }

    /// Force-removes every container labelled with this provider's owner, running or
    /// not, and returns how many were removed. Containers with another owner or no
    /// owner label (including those from versions that did not label) are left alone.
    pub async fn sweep_owned(&self) -> Result<usize, DockerError> {
        let Some(owner) = self.owner() else {
            return Ok(0);
        };
        let ids = self.engine.list_by_label(DOCKER_LABEL_OWNER, owner).await?;
        for id in &ids {
            self.engine.remove(id).await?;
        }
        Ok(ids.len())
    }

    /// Isolation settings applied to every workload container this provider starts.
    pub fn with_hardening(mut self, hardening: ContainerHardening) -> Self {
        self.hardening = hardening;
        self
    }

    /// User for workloads whose spec does not name one, so images that default
    /// to root can still run unprivileged.
    pub fn with_default_user(mut self, user: Option<String>) -> Self {
        self.default_user = user;
        self
    }

    pub fn hardening(&self) -> &ContainerHardening {
        &self.hardening
    }

    pub fn default_user(&self) -> Option<&str> {
        self.default_user.as_deref()
    }

    /// Enables egress violation events from the sidecar. The sidecar owns the
    /// network namespace the sandbox container joins, so a loopback host in
    /// `nats_url` is rewritten to `host.docker.internal`; on Linux the Docker
    /// host must resolve that name for the sidecar.
    pub fn with_violation_nats_url(mut self, nats_url: impl Into<String>) -> Self {
        self.violation_nats_url = Some(nats_url.into());
        self
    }

    /// Lets a lease's egress sidecar answer the Agent Vault's bind requests. A lease names its session and inject
    /// hosts in [`crate::VAULT_SESSION_ID_ENV`] and [`crate::VAULT_INJECT_HOSTS_ENV`]; a lease that names neither
    /// runs a sidecar with no vault responder, and a lease that names them on a provider without this config is
    /// refused. Loopback hosts in the URLs are rewritten for the sidecar like the violation NATS URL.
    pub fn with_vault_binding(mut self, config: VaultBindingSidecarConfig) -> Self {
        self.vault_binding = Some(config);
        self
    }

    /// Makes every egress sidecar this provider starts also trust the CA certificates in the PEM file at `path` when
    /// it verifies an upstream it re-encrypts to, besides the sidecar image's own roots. For a private upstream no
    /// public root signs. The file is mounted read-only into the sidecar, which runs as uid 65531, so that uid must
    /// be able to read it. Unset, the sidecar trusts only its image's roots.
    pub fn with_upstream_ca_file(mut self, path: impl Into<PathBuf>) -> Self {
        self.upstream_ca_file = Some(path.into());
        self
    }

    pub fn with_default_engine(egress_proxy_image: String) -> Result<Self, DockerError> {
        Ok(Self::new(Arc::new(BollardEngine::connect()?), egress_proxy_image))
    }

    pub fn with_lifecycle_emitter(&self, lifecycle: Option<Arc<dyn LifecycleEmitter>>) -> Self {
        Self {
            engine: Arc::clone(&self.engine),
            lifecycle,
            egress_proxy_image: self.egress_proxy_image.clone(),
            violation_nats_url: self.violation_nats_url.clone(),
            vault_binding: self.vault_binding.clone(),
            upstream_ca_file: self.upstream_ca_file.clone(),
            hardening: self.hardening.clone(),
            default_user: self.default_user.clone(),
            owner: self.owner.clone(),
            attempt: self.attempt.clone(),
        }
    }

    pub fn engine(&self) -> Arc<dyn DockerEngine> {
        Arc::clone(&self.engine)
    }

    /// Stops and removes a container started by this provider.
    pub async fn tear_down(
        &self,
        container_id: &str,
        lifecycle: Option<&dyn LifecycleEmitter>,
    ) -> Result<(), DockerError> {
        let engine = Arc::clone(&self.engine);
        let id = container_id.to_string();
        run_phase(
            lifecycle,
            SandboxPhase::Reclaim,
            Some(container_id.to_string()),
            || async move { engine.kill(&id).await },
        )
        .await
    }
}
