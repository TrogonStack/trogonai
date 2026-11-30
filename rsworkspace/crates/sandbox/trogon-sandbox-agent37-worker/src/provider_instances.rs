use std::collections::BTreeMap;

use trogon_sandbox_contract::{LeaseAttemptIdentity, LeaseId, Port, ProviderCleanupRequest, ProviderCleanupResponse};

use crate::check::ensure;
use crate::constants::{META_ATTEMPT, META_LEASE, META_NAME, META_OWNER, POLL, RETRY_ATTEMPTS};
use crate::create_requests::{CreateInstanceBody, PublicPortBody, ResourcesBody};
use crate::{
    Agent37ApiError, Agent37Provider, Agent37ProviderError, Instance, InstanceId, InstanceShape, InstanceStatus,
};

impl Agent37Provider {
    pub(crate) fn owned(&self, instance: &Instance) -> bool {
        instance.metadata(META_OWNER) == Some(self.owner.as_str())
    }

    async fn get_owned(&self, id: &InstanceId) -> Result<Instance, Agent37ProviderError> {
        let instance = self
            .api
            .get(id)
            .await?
            .ok_or(Agent37ProviderError::Backend("Instance is missing"))?;
        ensure(self.owned(&instance), Agent37ProviderError::Foreign("the instance"))?;
        Ok(instance)
    }

    pub(crate) async fn destroy_owned(&self, id: &InstanceId) -> Result<(), Agent37ProviderError> {
        let Some(instance) = self.api.get(id).await? else {
            return Ok(());
        };
        ensure(self.owned(&instance), Agent37ProviderError::Foreign("the instance"))?;
        self.api.delete(id).await?;
        Ok(())
    }

    pub(crate) async fn record_instance(
        &self,
        id: &InstanceId,
        identity: Option<&LeaseAttemptIdentity>,
    ) -> Result<(), Agent37ProviderError> {
        if let Some(identity) = identity {
            self.ledger
                .record_backend_receipt(identity, Self::receipt(id, &identity.lease_id)?)
                .await?;
        }
        Ok(())
    }

    /// Creates an instance and returns it once ownership and the durable receipt are in place.
    pub(crate) async fn create(
        &self,
        shape: InstanceShape,
        network: Option<&'static str>,
        exposed_ports: &[Port],
        identity: Option<&LeaseAttemptIdentity>,
    ) -> Result<Instance, Agent37ProviderError> {
        let name = format!("trogon-sandbox-{}", uuid::Uuid::new_v4().simple());
        let mut metadata = BTreeMap::new();
        metadata.insert(META_OWNER, self.owner.as_str());
        metadata.insert(META_NAME, name.as_str());
        if let Some(identity) = identity {
            metadata.insert(META_ATTEMPT, identity.target.attempt_id.as_str());
            metadata.insert(META_LEASE, identity.lease_id.as_str());
        }
        let body = CreateInstanceBody {
            template: self.config.template.as_str(),
            name: name.as_str(),
            resources: ResourcesBody {
                cpu: shape.cpu(),
                memory: shape.memory_gb(),
            },
            metadata,
            public_ports: exposed_ports
                .iter()
                .map(|port| PublicPortBody { port: port.get() })
                .collect(),
            network,
        };
        let body = serde_json::to_value(&body).map_err(Agent37ApiError::Decode)?;
        match self.api.create(&body).await {
            Ok(instance) => self.accept(instance, exposed_ports, identity).await,
            Err(error @ Agent37ApiError::InsufficientBalance) => {
                // A refused create made nothing, so there is nothing to reclaim and the attempt is closed.
                if let Some(identity) = identity {
                    self.refused
                        .lock()
                        .await
                        .insert(identity.target.attempt_id.as_str().to_owned());
                }
                Err(error.into())
            }
            Err(error) => {
                // A timed-out create may have succeeded; reclaim only this attempt's name.
                for instance in self.api.list().await? {
                    if self.owned(&instance) && instance.metadata(META_NAME) == Some(name.as_str()) {
                        self.record_instance(&instance.id, identity).await?;
                        self.destroy_owned(&instance.id).await?;
                    }
                }
                Err(error.into())
            }
        }
    }

    async fn accept(
        &self,
        instance: Instance,
        exposed_ports: &[Port],
        identity: Option<&LeaseAttemptIdentity>,
    ) -> Result<Instance, Agent37ProviderError> {
        if !self.owned(&instance) {
            // The instance was just created under a fresh unique name, so it is deleted rather than leaked when
            // the API does not echo the ownership metadata back.
            self.api.delete(&instance.id).await?;
            return Err(Agent37ProviderError::Foreign("the created instance"));
        }
        if let Err(error) = self.record_instance(&instance.id, identity).await {
            self.destroy_owned(&instance.id).await?;
            return Err(error);
        }
        let published = exposed_ports.iter().all(|port| {
            instance
                .public_ports()
                .iter()
                .any(|public| public.port == port.get() && public.url.starts_with("https://"))
        });
        if !published {
            self.destroy_owned(&instance.id).await?;
            return Err(Agent37ProviderError::Backend(
                "Agent37 did not publish every exposed port over https",
            ));
        }
        Ok(instance)
    }

    pub(crate) async fn wait_running(&self, id: &InstanceId) -> Result<(), Agent37ProviderError> {
        tokio::time::timeout(self.config.boot_timeout, async {
            loop {
                let instance = self
                    .api
                    .get(id)
                    .await?
                    .ok_or(Agent37ProviderError::Backend("Instance disappeared during boot"))?;
                ensure(
                    self.owned(&instance),
                    Agent37ProviderError::Foreign("the booting instance"),
                )?;
                match instance.status {
                    InstanceStatus::Running => return Ok(()),
                    status if status.is_terminal() => {
                        return Err(Agent37ProviderError::Backend("Instance failed to start"));
                    }
                    _ => tokio::time::sleep(POLL).await,
                }
            }
        })
        .await
        .map_err(|_| Agent37ProviderError::TimedOut("Instance boot"))?
    }

    /// Puts the instance to sleep with its memory saved.
    pub(crate) async fn sleep_instance(&self, id: &InstanceId) -> Result<(), Agent37ProviderError> {
        if self.get_owned(id).await?.status == InstanceStatus::Sleeping {
            return Ok(());
        }
        let mut attempts = 0;
        loop {
            attempts += 1;
            match self.api.sleep(id).await {
                Ok(()) => break,
                Err(error) if error.has_code("try_again") && attempts < RETRY_ATTEMPTS => {
                    tokio::time::sleep(POLL).await;
                }
                Err(error) if error.has_code("memory_not_saved") => {
                    return Err(Agent37ProviderError::Backend(
                        "Agent37 could not save the instance memory, so it was not put to sleep",
                    ));
                }
                Err(error) => return Err(error.into()),
            }
        }
        tokio::time::timeout(self.config.boot_timeout, async {
            loop {
                if self.get_owned(id).await?.status == InstanceStatus::Sleeping {
                    return Ok(());
                }
                tokio::time::sleep(POLL).await;
            }
        })
        .await
        .map_err(|_| Agent37ProviderError::TimedOut("Instance sleep"))?
    }

    /// Wakes a sleeping instance.
    pub(crate) async fn wake_instance(&self, id: &InstanceId) -> Result<(), Agent37ProviderError> {
        if self.get_owned(id).await?.status == InstanceStatus::Running {
            return Ok(());
        }
        let mut attempts = 0;
        let started = loop {
            attempts += 1;
            match self.api.start(id).await {
                Ok(status) => break status,
                Err(error) if error.has_code("try_again") && attempts < RETRY_ATTEMPTS => {
                    tokio::time::sleep(POLL).await;
                }
                Err(error) => return Err(error.into()),
            }
        };
        if started == InstanceStatus::Running {
            return Ok(());
        }
        self.wait_running(id).await
    }

    /// Tears down the attempt a cleanup request names, wherever its instance is.
    pub async fn cleanup_dispatch(&self, request: &ProviderCleanupRequest) -> ProviderCleanupResponse {
        // This worker's cleanups carry no signed scope, so none names a tenant for the ledger to check.
        self.ledger
            .cleanup(request, None, |state| async move {
                if state.backend_cleaned {
                    return Ok(());
                }
                let _guard = self.allocation.lock().await;
                let id = match state.receipt {
                    Some(receipt) => InstanceId::new(receipt.sandbox_id.as_str())?,
                    None if self
                        .refused
                        .lock()
                        .await
                        .contains(state.identity.target.attempt_id.as_str()) =>
                    {
                        return Ok(());
                    }
                    None => self.find_attempt_instance(&state.identity).await?,
                };
                if let Some(active) = self.active.lock().await.get(&state.identity.lease_id) {
                    ensure(active.instance == id, Agent37ProviderError::DifferentAttempt)?;
                }
                self.destroy_owned(&id).await?;
                self.active.lock().await.remove(&state.identity.lease_id);
                Ok::<_, Agent37ProviderError>(())
            })
            .await
    }

    async fn find_attempt_instance(&self, identity: &LeaseAttemptIdentity) -> Result<InstanceId, Agent37ProviderError> {
        let matches: Vec<Instance> = self
            .api
            .list()
            .await?
            .into_iter()
            .filter(|instance| {
                self.owned(instance)
                    && instance.metadata(META_ATTEMPT) == Some(identity.target.attempt_id.as_str())
                    && instance.metadata(META_LEASE) == Some(identity.lease_id.as_str())
            })
            .collect();
        let [instance] = matches.as_slice() else {
            return Err(Agent37ProviderError::Ambiguous);
        };
        self.record_instance(&instance.id, Some(identity)).await?;
        Ok(instance.id.clone())
    }

    pub(crate) async fn forget(&self, lease: &LeaseId) {
        self.active.lock().await.remove(lease);
    }
}
