use std::collections::BTreeMap;

use trogon_sandbox_contract::{GetSandboxDomainResponse, LeaseError, LeaseId, PortAccess};
use url::Url;

use crate::constants::DEFAULT_TIMEOUT;
use crate::denial::denial;
use crate::mutation_key::mutation_key;
use crate::{InstaboxProvider, InstaboxProviderError};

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
        let result = async {
            let record = self.record(lease).await?;
            let operation = self.api.suspend(&record.machine, mutation_key("suspend")).await?;
            self.api.wait_for(&operation, DEFAULT_TIMEOUT).await?;
            Ok(())
        }
        .await;
        result.map_err(|error| denial(lease, &error))
    }

    /// Resumes the lease's suspended machine.
    pub async fn resume(&self, lease: &LeaseId) -> Result<(), LeaseError> {
        let result = async {
            let record = self.record(lease).await?;
            let operation = self.api.resume(&record.machine, mutation_key("resume")).await?;
            let completed = self.api.wait_for(&operation, DEFAULT_TIMEOUT).await?;
            match completed
                .machine
                .and_then(|machine| machine.runtime.processes_preserved)
            {
                Some(true) => Ok(()),
                Some(false) => Err(InstaboxProviderError::Backend(
                    "InstaBox resumed the machine without preserving its processes",
                )),
                None => Err(InstaboxProviderError::Backend(
                    "InstaBox did not report whether the resumed processes were preserved",
                )),
            }
        }
        .await;
        result.map_err(|error| denial(lease, &error))
    }

    /// Ends the lease: its machine is deleted. A lease this worker does not hold is already ended.
    pub async fn release(&self, lease: &LeaseId) -> Result<(), InstaboxProviderError> {
        let _guard = self.allocation.lock().await;
        let Ok(record) = self.record(lease).await else {
            return Ok(());
        };
        self.destroy_owned(&record.machine).await?;
        self.forget(lease).await;
        Ok(())
    }
}
