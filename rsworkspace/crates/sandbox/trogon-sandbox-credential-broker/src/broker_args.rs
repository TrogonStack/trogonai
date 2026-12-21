use std::future::Future;
use std::sync::Arc;

use async_nats::{ConnectOptions, jetstream};
use clap::Parser;
use spiffe::SpiffeId;
use tokio_util::sync::CancellationToken;
use tracing::info;
use trogon_sandbox_observability::ObservabilityArgs;
use trogon_workload_identity::{JwtAudience, JwtBundleSource, UnixEndpoint};
use trogon_workload_registration::LiveRegistration;

use crate::registration_poller::RegistrationPoller;
use crate::{
    BrokerRunError, BrokerService, CredentialBroker, FenceMode, GrantRegistration, InProcessKey, ServiceSubscriptions,
    TlsRequiredClient, WorkloadAttestation, WorkloadGrants, WorkloadRegistrations,
};

/// Command line and environment configuration of the credential broker.
#[derive(Debug, Parser)]
#[command(
    name = "trogon-sandbox-credential-broker",
    about = "Issues short-lived scoped credential tokens over NATS"
)]
pub struct BrokerArgs {
    #[arg(long, env = "NATS_URL", default_value = "nats://127.0.0.1:4222")]
    pub nats_url: String,

    /// How a credential request without a policy fence is treated: `optional` accepts it (clients that predate
    /// the fence), `required` refuses it. A request that carries a fence is always verified against the
    /// committed policy record.
    #[arg(long, env = "SANDBOX_CREDENTIAL_FENCE_MODE", default_value = "optional")]
    pub fence_mode: FenceMode,

    /// Root key, the standard base64 encoding of 32 bytes.
    #[arg(long, env = "SANDBOX_KMS_KEY", hide_env_values = true)]
    pub kms_key: InProcessKey,

    /// The broker's own SPIFFE ID, the audience every grant request's JWT-SVID must name. Setting it turns on
    /// workload grants; without it every grant request is refused. Its trust domain is also the WIMSE trust domain of
    /// every agent subject and the trust domain of the registrations read.
    #[arg(
        long,
        env = "SANDBOX_CREDENTIAL_BROKER_SPIFFE_ID",
        requires_all = ["workload_api_socket", "grant_registrations"]
    )]
    pub spiffe_id: Option<SpiffeId>,

    /// The local SPIRE agent's Workload API socket, `unix:///absolute/path`. The broker streams the JWT bundles of its
    /// own trust domain and of every federated one from it, so key rotation needs no restart.
    #[arg(long, env = "SPIFFE_ENDPOINT_SOCKET", value_parser = UnixEndpoint::new)]
    pub workload_api_socket: Option<UnixEndpoint>,

    /// The registration scopes whose agents may get grants, each `tenant/project@recovery-fence`. Each scope's live
    /// registration snapshot is read from NATS and followed as the producer republishes it.
    #[arg(
        long = "grant-registration",
        env = "SANDBOX_CREDENTIAL_GRANT_REGISTRATIONS",
        value_delimiter = ',',
        requires = "spiffe_id"
    )]
    pub grant_registrations: Vec<GrantRegistration>,

    #[command(flatten)]
    pub observability: ObservabilityArgs,
}

impl BrokerArgs {
    /// Connects to NATS, builds the broker and subscribes to the request subjects. When workload grants are
    /// configured, the one NATS connection requires TLS (ADR#0081), and the SPIRE bundle stream and the registration
    /// readers run until `drivers` is cancelled.
    pub async fn connect(&self, drivers: &CancellationToken) -> Result<ServiceSubscriptions, BrokerRunError> {
        self.check_grant_registrations()?;
        let signs_grants = self.spiffe_id.is_some();
        let tls = if signs_grants {
            Some(TlsRequiredClient::connect(ConnectOptions::new(), &self.nats_url).await?)
        } else {
            None
        };
        let client = match &tls {
            Some(tls) => tls.client().clone(),
            None => ConnectOptions::new().connect(&self.nats_url).await?,
        };
        let jetstream = jetstream::new(client.clone());
        let mut broker =
            CredentialBroker::jetstream(jetstream.clone(), Arc::new(self.kms_key.clone()), self.fence_mode).await?;
        if let Some(grants) = self.workload_grants(&jetstream, drivers)? {
            broker = broker.with_grants(grants);
        }
        let service = Arc::new(BrokerService::new(Arc::new(broker)));
        let subscriptions = match tls {
            Some(tls) => service.subscribe_over_tls(tls).await?,
            None => service.subscribe(client.clone()).await?,
        };
        self.observability.health().started_with_nats(&client);
        info!(nats_url = %self.nats_url, signs_grants, "credential broker subscribed");
        Ok(subscriptions)
    }

    /// Refuses two grant registrations for one tenant and project: they would hold one registration slot, and each
    /// poller would withdraw the other's set.
    fn check_grant_registrations(&self) -> Result<(), BrokerRunError> {
        let mut seen = std::collections::BTreeSet::new();
        for scope in &self.grant_registrations {
            if !seen.insert((scope.tenant(), scope.project())) {
                return Err(BrokerRunError::DuplicateGrantRegistration {
                    tenant: scope.tenant().to_owned(),
                    project: scope.project().to_owned(),
                });
            }
        }
        Ok(())
    }

    /// Starts what grant attestation reads, or returns `None` when no SPIFFE ID is configured.
    fn workload_grants(
        &self,
        jetstream: &jetstream::Context,
        drivers: &CancellationToken,
    ) -> Result<Option<WorkloadGrants>, BrokerRunError> {
        let (Some(spiffe_id), Some(socket)) = (&self.spiffe_id, &self.workload_api_socket) else {
            return Ok(None);
        };
        let trust_domain = spiffe_id.trust_domain_name();
        let audience = JwtAudience::new(&spiffe_id.to_string()).map_err(BrokerRunError::Audience)?;
        let scopes = self
            .grant_registrations
            .iter()
            .map(|scope| {
                LiveRegistration::new(scope.tenant(), scope.project(), trust_domain, scope.recovery_fence())
                    .map_err(BrokerRunError::Registration)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let (bundles, bundle_driver) = JwtBundleSource::new(socket.clone());
        let registrations = WorkloadRegistrations::new();
        let attestation =
            WorkloadAttestation::new(audience, bundles, registrations.clone()).map_err(BrokerRunError::Audience)?;
        tokio::spawn(bundle_driver.run(drivers.clone()));
        for live in scopes {
            let poller = RegistrationPoller::new(jetstream.clone(), live, registrations.clone());
            tokio::spawn(poller.run(drivers.clone()));
        }
        info!(%spiffe_id, workload_api = %socket.as_uri(), scopes = self.grant_registrations.len(), "workload grant attestation started");
        Ok(Some(WorkloadGrants::new(trust_domain, attestation)))
    }

    /// Serves credential requests until `shutdown` completes.
    pub async fn serve(&self, shutdown: impl Future<Output = ()>) -> Result<(), BrokerRunError> {
        let health = self.observability.health().clone();
        let drivers = CancellationToken::new();
        let _stop_drivers = drivers.clone().drop_guard();
        self.connect(&drivers)
            .await?
            .run(async move {
                shutdown.await;
                health.begin_shutdown();
            })
            .await;
        Ok(())
    }
}
