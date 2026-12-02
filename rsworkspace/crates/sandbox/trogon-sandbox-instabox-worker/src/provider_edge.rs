use std::collections::BTreeMap;

use trogon_sandbox_contract::{GetSandboxDomainResponse, LeaseError, LeaseId, PortAccess};
use url::Url;

use crate::check::ensure;
use crate::provider_lease::{denial, mutation_key};
use crate::{InstaboxProvider, InstaboxProviderError, MachineId};

impl InstaboxProvider {
    /// Where an exposed port of the lease can be reached. The URL is the capability and carries no credentials.
    pub async fn get_domain(&self, lease: &LeaseId, port: u16) -> GetSandboxDomainResponse {
        let record = match self.record(lease).await {
            Ok(record) => record,
            Err(error) => return GetSandboxDomainResponse::Denied(denial(lease, &error)),
        };
        let Some(public) = record.public_urls.get(&port) else {
            return GetSandboxDomainResponse::PortNotExposed;
        };
        let Ok(url) = Url::parse(public) else {
            return GetSandboxDomainResponse::Denied(LeaseError::Backend {
                message: "InstaBox reported an unusable public port URL".to_owned(),
            });
        };
        let Some(host) = url.host_str().filter(|_| url.scheme() == "https") else {
            return GetSandboxDomainResponse::Denied(LeaseError::Backend {
                message: "InstaBox reported a public port URL without an HTTPS host".to_owned(),
            });
        };
        GetSandboxDomainResponse::Available {
            endpoint: format!("{host}:{}", url.port_or_known_default().unwrap_or(443)),
            url: None,
            expires_at: None,
            access: Some(PortAccess {
                base_url: public.trim_end_matches('/').to_owned(),
                headers: BTreeMap::new(),
            }),
        }
    }

    /// Suspends the lease's machine.
    pub async fn pause(&self, lease: &LeaseId) -> Result<(), LeaseError> {
        let record = self.record(lease).await.map_err(|error| denial(lease, &error))?;
        self.api
            .suspend(&record.machine, mutation_key("suspend"))
            .await
            .map(|_| ())
            .map_err(|error| denial(lease, &InstaboxProviderError::from(error)))
    }

    /// Resumes the lease's suspended machine.
    pub async fn resume(&self, lease: &LeaseId) -> Result<(), LeaseError> {
        let record = self.record(lease).await.map_err(|error| denial(lease, &error))?;
        let operation = self
            .api
            .resume(&record.machine, mutation_key("resume"))
            .await
            .map_err(|error| denial(lease, &InstaboxProviderError::from(error)))?;
        if operation
            .machine
            .as_ref()
            .and_then(|machine| machine.runtime.processes_preserved)
            == Some(false)
        {
            return Err(denial(
                lease,
                &InstaboxProviderError::Backend("InstaBox resumed the machine without preserving its processes"),
            ));
        }
        Ok(())
    }

    /// Ends the lease: its machine is deleted. A lease this worker does not hold is already ended.
    pub async fn release(&self, lease: &LeaseId) -> Result<(), InstaboxProviderError> {
        let _guard = self.allocation.lock().await;
        let Ok(record) = self.record(lease).await else {
            return Ok(());
        };
        self.destroy_for_release(&record.machine).await?;
        self.forget(lease).await;
        Ok(())
    }

    async fn destroy_for_release(&self, machine: &MachineId) -> Result<(), InstaboxProviderError> {
        let Some(current) = self.api.get(machine).await? else {
            return Ok(());
        };
        ensure(
            current.owned_by(&self.owner),
            InstaboxProviderError::Foreign("the machine"),
        )?;
        self.api.delete(machine, mutation_key("delete")).await?;
        Ok(())
    }
}
