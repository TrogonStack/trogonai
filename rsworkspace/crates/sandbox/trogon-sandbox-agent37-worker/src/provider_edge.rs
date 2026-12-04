use std::collections::BTreeMap;

use trogon_sandbox_contract::{GetSandboxDomainResponse, LeaseError, LeaseId, PortAccess};
use url::Url;

use crate::{Agent37Provider, Agent37ProviderError};

/// How a failed lease operation is reported to the caller.
pub(crate) fn denial(lease: &LeaseId, error: &Agent37ProviderError) -> LeaseError {
    match error {
        Agent37ProviderError::NotHeld => LeaseError::LeaseNotFound {
            lease_id: lease.clone(),
        },
        // A request the worker declines to run is the caller's to correct; only a failure on the way is a backend fault.
        Agent37ProviderError::Rejected(reason) => LeaseError::InvalidSpec {
            reason: (*reason).to_owned(),
        },
        other => LeaseError::Backend {
            message: other.to_string(),
        },
    }
}

impl Agent37Provider {
    /// Where an exposed port of the lease can be reached. Agent37 public port URLs carry no authentication, so
    /// the URL itself is the capability and is handed out only to the lease's caller.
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
                message: "Agent37 reported an unusable public port URL".to_owned(),
            });
        };
        let Some(host) = url.host_str() else {
            return GetSandboxDomainResponse::Denied(LeaseError::Backend {
                message: "Agent37 reported a public port URL without a host".to_owned(),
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

    /// Puts the lease's instance to sleep, memory included.
    pub async fn pause(&self, lease: &LeaseId) -> Result<(), LeaseError> {
        let record = self.record(lease).await.map_err(|error| denial(lease, &error))?;
        self.sleep_instance(&record.instance)
            .await
            .map_err(|error| denial(lease, &error))
    }

    /// Wakes a sleeping instance.
    pub async fn thaw(&self, lease: &LeaseId) -> Result<(), LeaseError> {
        let record = self.record(lease).await.map_err(|error| denial(lease, &error))?;
        self.wake_instance(&record.instance)
            .await
            .map_err(|error| denial(lease, &error))
    }

    /// Ends the lease: its instance is deleted. A lease this worker does not hold is already ended.
    pub async fn release(&self, lease: &LeaseId) -> Result<(), Agent37ProviderError> {
        let _guard = self.allocation.lock().await;
        let Ok(record) = self.record(lease).await else {
            return Ok(());
        };
        self.destroy_owned(&record.instance).await?;
        self.forget(lease).await;
        Ok(())
    }
}
