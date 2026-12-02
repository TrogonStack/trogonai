use std::collections::BTreeMap;

use trogon_sandbox_contract::{LeaseAttemptIdentity, Port};
use url::Url;

use crate::check::ensure;
use crate::constants::{META_ATTEMPT, META_LEASE, META_NAME, META_OWNER, POLL};
use crate::machine_size::MachineSize;
use crate::provider_lease::mutation_key;
use crate::{InstaboxProvider, InstaboxProviderError, Machine, MachineId, MachineState, Operation};

impl InstaboxProvider {
    pub(crate) fn owns(&self, machine: &Machine) -> bool {
        machine.owned_by(&self.owner)
    }

    async fn get_owned(&self, id: &MachineId) -> Result<Option<Machine>, InstaboxProviderError> {
        let Some(machine) = self.api.get(id).await? else {
            return Ok(None);
        };
        ensure(self.owns(&machine), InstaboxProviderError::Foreign("the machine"))?;
        Ok(Some(machine))
    }

    pub(crate) async fn destroy_owned(&self, id: &MachineId) -> Result<(), InstaboxProviderError> {
        if self.get_owned(id).await?.is_none() {
            return Ok(());
        }
        self.api.delete(id, mutation_key("delete")).await?;
        Ok(())
    }

    pub(crate) async fn record_machine(
        &self,
        id: &MachineId,
        identity: Option<&LeaseAttemptIdentity>,
    ) -> Result<(), InstaboxProviderError> {
        if let Some(identity) = identity {
            self.ledger
                .record_backend_receipt(identity, Self::receipt(id, &identity.lease_id)?)
                .await?;
        }
        Ok(())
    }

    async fn wait_for_running(&self, id: &MachineId, require_owner: bool) -> Result<Machine, InstaboxProviderError> {
        tokio::time::timeout(self.config.boot_timeout(), async {
            loop {
                let Some(machine) = self.api.get(id).await? else {
                    tokio::time::sleep(POLL).await;
                    continue;
                };
                ensure(
                    !require_owner || self.owns(&machine),
                    InstaboxProviderError::Foreign("the booting machine"),
                )?;
                if machine.state == MachineState::Running && machine.runtime.ready {
                    return Ok(machine);
                }
                if machine.state.is_terminal() {
                    return Err(InstaboxProviderError::Backend("the machine failed to start"));
                }
                tokio::time::sleep(POLL).await;
            }
        })
        .await
        .map_err(|_| InstaboxProviderError::TimedOut("machine boot"))?
    }

    /// Waits for a machine this worker just created. Ownership is checked by [`Self::accept_machine`] once the
    /// machine is up, because the API may not echo metadata on the create response's machine.
    async fn wait_created(&self, id: &MachineId) -> Result<Machine, InstaboxProviderError> {
        self.wait_for_running(id, false).await
    }

    pub(crate) async fn publish_ports(
        &self,
        machine: &MachineId,
        ports: &[Port],
    ) -> Result<BTreeMap<u16, String>, InstaboxProviderError> {
        let mut public_urls = BTreeMap::new();
        for port in ports {
            let published = self
                .api
                .publish_port_with_access(machine, port.get(), "public", mutation_key("port"))
                .await?;
            ensure(
                published.port == port.get(),
                InstaboxProviderError::Backend("InstaBox published a different port"),
            )?;
            let url = Url::parse(&published.url)
                .map_err(|_| InstaboxProviderError::Backend("InstaBox returned an unusable public port URL"))?;
            ensure(
                url.scheme() == "https" && url.host_str().is_some(),
                InstaboxProviderError::Backend("InstaBox did not publish the exposed port over https"),
            )?;
            public_urls.insert(port.get(), published.url);
        }
        Ok(public_urls)
    }

    async fn accept_machine(
        &self,
        operation: Operation,
        identity: Option<&LeaseAttemptIdentity>,
    ) -> Result<Machine, InstaboxProviderError> {
        let id = operation.machine_id.clone();
        if let Err(error) = self.api.wait_for(&operation, self.config.boot_timeout()).await {
            let _ = self.api.delete(&id, mutation_key("delete")).await;
            return Err(error.into());
        }
        let machine = match self.wait_created(&id).await {
            Ok(machine) => machine,
            Err(error) => {
                let _ = self.api.delete(&id, mutation_key("delete")).await;
                return Err(error);
            }
        };
        if !self.owns(&machine) {
            // A machine just created under a fresh unique name is deleted rather than leaked when the API does not
            // echo the ownership metadata back.
            let _ = self.api.delete(&id, mutation_key("delete")).await;
            return Err(InstaboxProviderError::Foreign("the created machine"));
        }
        if let Err(error) = self.record_machine(&id, identity).await {
            let _ = self.destroy_owned(&id).await;
            return Err(error);
        }
        Ok(machine)
    }

    /// A timed-out create may have succeeded; reclaims only the machine this attempt named.
    async fn reclaim(&self, name: &str, identity: Option<&LeaseAttemptIdentity>) -> Result<(), InstaboxProviderError> {
        for machine in self.api.list().await? {
            if self.owns(&machine) && machine.metadata(META_NAME) == Some(name) {
                self.record_machine(&machine.id, identity).await?;
                self.destroy_owned(&machine.id).await?;
            }
        }
        Ok(())
    }

    pub(crate) async fn create_machine(
        &self,
        size: MachineSize,
        identity: Option<&LeaseAttemptIdentity>,
    ) -> Result<Machine, InstaboxProviderError> {
        let name = format!("trogon-sandbox-{}", uuid::Uuid::new_v4().simple());
        let mut metadata = BTreeMap::new();
        metadata.insert(META_OWNER.to_owned(), self.owner.clone());
        metadata.insert(META_NAME.to_owned(), name.clone());
        if let Some(identity) = identity {
            metadata.insert(META_ATTEMPT.to_owned(), identity.target.attempt_id.as_str().to_owned());
            metadata.insert(META_LEASE.to_owned(), identity.lease_id.as_str().to_owned());
        }
        let body = serde_json::json!({
            "name": name.clone(),
            "templateId": self.config.template().as_str(),
            "vcpus": size.vcpus,
            "memMiB": size.mem_mib,
            "metadata": metadata,
        });
        // A targeted create is retried under one stable key, so InstaBox cannot make two machines for one attempt.
        let key = identity.map_or_else(
            || mutation_key("create"),
            |identity| format!("instabox-create-{}", identity.target.attempt_id.as_str()),
        );
        match self.api.create(&body, &key).await {
            Ok(operation) => match self.accept_machine(operation, identity).await {
                Ok(machine) => Ok(machine),
                Err(error) => Err(self.refuse(identity, error).await),
            },
            Err(error) => match self.reclaim(&name, identity).await {
                // Nothing was allocated, so the attempt is durably closed instead of leaving cleanup to search for
                // a machine that was never made.
                Ok(()) => Err(self.refuse(identity, error).await),
                Err(recovery) => Err(InstaboxProviderError::ReclaimFailed {
                    create: error,
                    recovery: Box::new(recovery),
                }),
            },
        }
    }

    pub(crate) async fn find_attempt_machine(
        &self,
        identity: &LeaseAttemptIdentity,
    ) -> Result<MachineId, InstaboxProviderError> {
        let matches: Vec<Machine> = self
            .api
            .list()
            .await?
            .into_iter()
            .filter(|machine| {
                self.owns(machine)
                    && machine.metadata(META_ATTEMPT) == Some(identity.target.attempt_id.as_str())
                    && machine.metadata(META_LEASE) == Some(identity.lease_id.as_str())
            })
            .collect();
        let [machine] = matches.as_slice() else {
            return Err(InstaboxProviderError::Ambiguous);
        };
        self.record_machine(&machine.id, Some(identity)).await?;
        Ok(machine.id.clone())
    }
}
