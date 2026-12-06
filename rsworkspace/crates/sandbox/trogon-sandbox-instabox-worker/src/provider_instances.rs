use std::collections::BTreeMap;

use reqwest::StatusCode;
use serde::Serialize;
use trogon_sandbox_contract::{LeaseAttemptIdentity, Port};
use url::Url;

use crate::check::ensure;
use crate::constants::{DEFAULT_TIMEOUT, META_ATTEMPT, META_LEASE, META_NAME, META_OWNER, POLL};
use crate::machine_size::MachineSize;
use crate::mutation_key::mutation_key;
use crate::{InstaboxApiError, InstaboxProvider, InstaboxProviderError, Machine, MachineId, MachineState, Operation};

fn create_was_rejected(error: &InstaboxApiError) -> bool {
    matches!(
        error,
        InstaboxApiError::UrlPath
            | InstaboxApiError::InvalidIdempotencyKey
            | InstaboxApiError::Status {
                status: StatusCode::BAD_REQUEST
                    | StatusCode::UNAUTHORIZED
                    | StatusCode::PAYMENT_REQUIRED
                    | StatusCode::FORBIDDEN
                    | StatusCode::NOT_FOUND
                    | StatusCode::UNPROCESSABLE_ENTITY
                    | StatusCode::TOO_MANY_REQUESTS,
                code: Some(_),
            }
    )
}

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
        if self.get_owned(id).await?.is_some() {
            self.delete_machine(id).await?;
        }
        Ok(())
    }

    async fn get_assigned(&self, id: &MachineId) -> Result<Option<Machine>, InstaboxProviderError> {
        let machine = self.api.get(id).await?;
        if let Some(machine) = &machine {
            // A create response or durable receipt identifies the machine even when metadata was not echoed.
            ensure(
                machine.metadata(META_OWNER).is_none() || self.owns(machine),
                InstaboxProviderError::Foreign("the assigned machine"),
            )?;
        }
        Ok(machine)
    }

    pub(crate) async fn destroy_assigned(&self, id: &MachineId) -> Result<bool, InstaboxProviderError> {
        let present = self.get_assigned(id).await?.is_some();
        if present {
            self.delete_machine(id).await?;
        }
        Ok(present)
    }

    async fn delete_machine(&self, id: &MachineId) -> Result<Option<Operation>, InstaboxProviderError> {
        let Some(operation) = self.api.delete(id, mutation_key("delete")).await? else {
            return Ok(None);
        };
        Ok(Some(self.api.wait_for(&operation, DEFAULT_TIMEOUT).await?))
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

    async fn wait_created(&self, id: &MachineId) -> Result<Machine, InstaboxProviderError> {
        tokio::time::timeout(self.config.boot_timeout(), async {
            loop {
                let Some(machine) = self.api.get(id).await? else {
                    tokio::time::sleep(POLL).await;
                    continue;
                };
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
            let url = Url::parse(&published.url).map_err(InstaboxProviderError::PublicPortUrl)?;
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
            let create_settled = matches!(error, InstaboxApiError::OperationFailed { .. });
            return Err(self.rollback_machine(&id, identity, error.into(), create_settled).await);
        }
        let accepted = async {
            let machine = self.wait_created(&id).await?;
            ensure(
                self.owns(&machine),
                InstaboxProviderError::Foreign("the created machine"),
            )?;
            self.record_machine(&id, identity).await?;
            Ok(machine)
        };
        match accepted.await {
            Ok(machine) => Ok(machine),
            Err(error) => Err(self.rollback_machine(&id, identity, error, true).await),
        }
    }

    pub(crate) async fn rollback_machine(
        &self,
        id: &MachineId,
        identity: Option<&LeaseAttemptIdentity>,
        cause: InstaboxProviderError,
        create_settled: bool,
    ) -> InstaboxProviderError {
        let cleanup = async {
            let observed = self.get_assigned(id).await?;
            let recording = match &observed {
                Some(machine) => self.record_machine(&machine.id, identity).await,
                None => Ok(()),
            };
            let deleted = self.delete_machine(id).await?;
            ensure(
                deleted.is_some() || observed.is_some() || create_settled,
                InstaboxProviderError::Ambiguous,
            )?;
            recording
        };
        match cleanup.await {
            Ok(()) => self.refuse(identity, cause).await,
            Err(recovery) => InstaboxProviderError::ReclaimFailed {
                allocation: Box::new(cause),
                recovery: Box::new(recovery),
            },
        }
    }

    async fn reclaim(&self, name: &str, identity: Option<&LeaseAttemptIdentity>) -> Result<(), InstaboxProviderError> {
        let mut candidates = self
            .api
            .list_matching_metadata(&[(META_OWNER, &self.owner), (META_NAME, name)])
            .await?
            .into_iter()
            .filter(|machine| self.owns(machine) && machine.metadata(META_NAME) == Some(name));
        let machine = candidates.next().ok_or(InstaboxProviderError::Ambiguous)?;
        ensure(candidates.next().is_none(), InstaboxProviderError::Ambiguous)?;
        self.record_machine(&machine.id, identity).await?;
        self.destroy_owned(&machine.id).await
    }

    pub(crate) async fn create_machine(
        &self,
        size: MachineSize,
        identity: Option<&LeaseAttemptIdentity>,
    ) -> Result<Machine, InstaboxProviderError> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct CreateMachine<'a> {
            name: &'a str,
            template_id: &'a str,
            vcpus: u32,
            #[serde(rename = "memMiB")]
            mem_mib: u32,
            metadata: BTreeMap<String, String>,
        }

        let name = format!("trogon-sandbox-{}", uuid::Uuid::new_v4().simple());
        let mut metadata = BTreeMap::new();
        metadata.insert(META_OWNER.to_owned(), self.owner.clone());
        metadata.insert(META_NAME.to_owned(), name.clone());
        if let Some(identity) = identity {
            metadata.insert(META_ATTEMPT.to_owned(), identity.target.attempt_id.as_str().to_owned());
            metadata.insert(META_LEASE.to_owned(), identity.lease_id.as_str().to_owned());
        }
        let body = CreateMachine {
            name: &name,
            template_id: self.config.template().as_str(),
            vcpus: size.vcpus,
            mem_mib: size.mem_mib,
            metadata,
        };
        let key = identity.map_or_else(
            || mutation_key("create"),
            |identity| format!("instabox-create-{}", identity.target.attempt_id.as_str()),
        );
        match self.api.create(body, &key).await {
            Ok(operation) => self.accept_machine(operation, identity).await,
            Err(error) if create_was_rejected(&error) => Err(self.refuse(identity, error).await),
            Err(error) => match self.reclaim(&name, identity).await {
                Ok(()) => Err(self.refuse(identity, error).await),
                Err(recovery) => Err(InstaboxProviderError::ReclaimFailed {
                    allocation: Box::new(error.into()),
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
            .list_matching_metadata(&[
                (META_OWNER, &self.owner),
                (META_ATTEMPT, identity.target.attempt_id.as_str()),
                (META_LEASE, identity.lease_id.as_str()),
            ])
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
