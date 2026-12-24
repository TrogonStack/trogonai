//! SPIRE issues distinct identities for the gateway and each registered agent.
//! The service API accepts a single audience and never forwards that credential.
use super::*;
use spiffe::WorkloadApiClient;
use std::time::SystemTime;
use tokio::net::UnixStream;
use tokio_util::sync::CancellationToken;
use trogon_workload_identity::{
    ConfidentialHop, JwtAudience, JwtBundleSource, JwtSvidVerifier, RegistrationBinding, UnixEndpoint, VerifiedJwtSvid,
    WorkloadRole,
};

pub struct Identities {
    agents: Vec<RegistrationBinding>,
    gateway: RegistrationBinding,
    ingress: JwtSvidVerifier,
    control: JwtSvidVerifier,
    endpoint: UnixEndpoint,
    shutdown: CancellationToken,
    /// Skips the Workload API, which only the Compose demo runs.
    #[cfg(test)]
    attested: bool,
}

impl Drop for Identities {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

pub struct Caller {
    agent: String,
    evidence: VerifiedJwtSvid,
}

impl Caller {
    pub fn agent(&self) -> &str {
        &self.agent
    }

    pub fn require_live(&self) -> Result<(), Code> {
        (self.evidence.expires_at() > SystemTime::now())
            .then_some(())
            .ok_or(Code::UNAUTHORIZED)
    }
}

impl Identities {
    pub async fn open(tenant: &TenantAccount) -> Result<Arc<Self>, ()> {
        let endpoint = Self::endpoint()?;
        let (source, driver) = JwtBundleSource::new(endpoint.clone());
        let identities = Arc::new(Self::new(tenant, endpoint, &source)?);
        tokio::spawn(driver.run(identities.shutdown.clone()));
        tokio::time::timeout(Duration::from_secs(20), async {
            while source.current().is_err() {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            identities.verify_gateway().await
        })
        .await
        .map_err(|_| ())??;
        Ok(identities)
    }

    #[cfg(test)]
    pub fn attested(tenant: &TenantAccount) -> Result<Arc<Self>, ()> {
        let endpoint = Self::endpoint()?;
        let (source, _) = JwtBundleSource::new(endpoint.clone());
        let mut identities = Self::new(tenant, endpoint, &source)?;
        identities.attested = true;
        Ok(Arc::new(identities))
    }

    fn endpoint() -> Result<UnixEndpoint, ()> {
        UnixEndpoint::new(&format!("unix://{}", constants::SOCKET)).map_err(|_| ())
    }

    fn new(tenant: &TenantAccount, endpoint: UnixEndpoint, source: &JwtBundleSource) -> Result<Self, ()> {
        let verifier = |audience| {
            JwtSvidVerifier::new(JwtAudience::new(audience).map_err(|_| ())?, source.clone())
                .with_leeway(Duration::ZERO)
                .map_err(|_| ())
        };
        let agents = constants::AGENTS
            .into_iter()
            .map(|name| {
                RegistrationBinding::new(
                    &format!("spiffe://provider.test/agent/{name}"),
                    tenant.as_str(),
                    "project",
                    WorkloadRole::Agent,
                    Some(name),
                )
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| ())?;
        let gateway = RegistrationBinding::new(
            constants::GATEWAY,
            tenant.as_str(),
            "project",
            WorkloadRole::LlmGateway,
            None,
        )
        .map_err(|_| ())?;
        Ok(Self {
            agents,
            gateway,
            endpoint,
            ingress: verifier(constants::GATEWAY)?,
            control: verifier(constants::CONTROL)?,
            shutdown: CancellationToken::new(),
            #[cfg(test)]
            attested: false,
        })
    }

    pub fn registered(&self, tenant: &TenantAccount, name: &str) -> bool {
        self.agents.iter().any(|binding| {
            binding.tenant() == tenant.as_str()
                && binding.project() == self.gateway.project()
                && binding.role() == WorkloadRole::Agent
                && binding.application_id().is_some_and(|id| id.as_str() == name)
        })
    }

    pub fn authenticate(&self, headers: &mut HeaderMap, hop: &ConfidentialHop) -> Result<Caller, Code> {
        let denied = Code::UNAUTHORIZED;
        let mut values = headers.get_all(header::AUTHORIZATION).iter();
        let value = values.next().ok_or(denied)?.to_str().map_err(|_| denied)?;
        if values.next().is_some() {
            return Err(denied);
        }
        let token = value.strip_prefix("Bearer ").ok_or(denied)?;
        let evidence = self.ingress.verify(token, hop).map_err(|_| denied)?;
        headers.remove(header::AUTHORIZATION);
        let binding = self
            .agents
            .iter()
            .find(|binding| {
                binding.spiffe_id() == evidence.workload_id().as_spiffe_id()
                    && binding.role() == WorkloadRole::Agent
                    && binding.tenant() == self.gateway.tenant()
                    && binding.project() == self.gateway.project()
            })
            .ok_or(Code::FORBIDDEN)?;
        Ok(Caller {
            agent: binding.application_id().ok_or(denied)?.as_str().to_owned(),
            evidence,
        })
    }

    pub async fn verify_gateway(&self) -> Result<(), ()> {
        #[cfg(test)]
        if self.attested {
            return Ok(());
        }

        tokio::time::timeout(Duration::from_secs(5), self.fetch_gateway())
            .await
            .map_err(|_| ())?
    }

    async fn fetch_gateway(&self) -> Result<(), ()> {
        // Bind hop evidence to the actual Workload API transport. A reconnect
        // requires a new peer check, so this channel only accepts one stream.
        let socket = UnixStream::connect(constants::SOCKET).await.map_err(|_| ())?;
        let hop = ConfidentialHop::unix_socket(&socket).map_err(|_| ())?;
        let mut socket = Some(socket);
        let channel = tonic::transport::Endpoint::from_static("http://localhost")
            .connect_with_connector(tower::service_fn(move |_| {
                std::future::ready(
                    socket
                        .take()
                        .map(hyper_util::rt::TokioIo::new)
                        .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotConnected)),
                )
            }))
            .await
            .map_err(|_| ())?;
        let client = WorkloadApiClient::new_with_channel(self.endpoint.endpoint(), channel);
        let svid = client
            .fetch_jwt_svid([constants::CONTROL], Some(self.gateway.spiffe_id()))
            .await
            .map_err(|_| ())?;
        let verified = self.control.verify(svid.token(), &hop).map_err(|_| ())?;
        (verified.workload_id().as_spiffe_id() == self.gateway.spiffe_id()
            && self.gateway.role() == WorkloadRole::LlmGateway)
            .then_some(())
            .ok_or(())
    }
}

pub fn app_id(deployment: &Binding) -> String {
    format!("app-{}", hex::encode(Sha256::digest(deployment)))
}

pub struct Gateway {
    pub identities: Arc<Identities>,
    pub owner: SubjectPrincipal,
    pub app: String,
    pub registration: Option<(Account, Registration)>,
}

#[async_trait::async_trait]
impl local_gateway_tests::GatewayIdentity for Gateway {
    fn spiffe_id(&self) -> &str {
        constants::GATEWAY
    }
    fn app_id(&self) -> &str {
        &self.app
    }

    async fn verify(&self, owner: &SubjectPrincipal) -> Result<(), ()> {
        if owner != &self.owner {
            return Err(());
        }
        self.identities.verify_gateway().await?;
        if let Some((account, expected)) = &self.registration
            && account.registration().await.map_err(|_| ())?.as_ref() != Some(expected)
        {
            return Err(());
        }
        Ok(())
    }
}
