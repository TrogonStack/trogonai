//! Prepare one journaled registry handoff worker from live approvals and
//! measured guest release bytes. Does not compile or bind the guest.

use std::sync::Arc;

use trogon_team_nats::VerifiedBrokerAccount;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_session::layout::WorkspaceRoot;

use super::super::grants::harness::{host, turn};
use super::approvals;
use super::plan;
use super::*;
use crate::provider_connection::monitored_session_writer::HandoffWorkerDeployment;
use crate::provider_connection::session_rpc::{ManagedRelease, PreissuedSessionReview, RegistryAssignmentPins};
use crate::provider_connection::transport::ProviderTransport;
use crate::provider_connection::validation::session::{AttemptApprovals, SupervisedSessionScope};

/// Issue once per Session. Reuse the same pins for refused startup checks
/// without copying the single-use model transport.
pub(super) async fn prepare<'a>(
    session: &'a ManagedSession,
    routes: &Arc<Routes>,
    broker: &'a Broker,
    custody: &'a SessionCustody,
    model: &str,
    caller: &str,
    prefix: &str,
) -> (
    impl Fn() -> HandoffWorkerDeployment<'a> + use<'a>,
    PreissuedSessionReview,
    (Upstream, ProviderTransport),
    PinnedSessionTurn,
) {
    let ready = session.verify(routes).await.unwrap();
    let issued = approvals::Issued::new(broker, session, routes, model).await;
    let (launch, policy) = issued.read(broker).await;
    let sources = issued.sources.as_ref().expect("issued source grants");
    let inventory = &session.history.owners.inventory;
    let outcome_writer = inventory.outcome_writer();
    let scope = SupervisedSessionScope {
        tenant: routes.tenant.clone(),
        key: session.history.key.clone(),
        caller: plan::launch_owner(),
    };
    let pins = RegistryAssignmentPins {
        scope,
        launch: launch.launch,
        access: issued.primary_pins(),
        sources: sources.grants.clone(),
    };
    let reader = AttemptApprovals::open(&broker.approval_reader().await, pins.scope.tenant.clone())
        .await
        .unwrap();
    let row = super::super::super::super::provider_wire::ProviderWire::for_driver(&policy.driver);
    let upstream = Upstream::prepare(row).await.unwrap();
    let (monitor, writer, lease) = broker.leases.as_ref().unwrap().writer_inputs();
    let path = crate::guest_artifacts::required_component("trogonai-durable-bound-embed.wasm");
    let bytes: Arc<[u8]> = std::fs::read(path).unwrap().into();
    let registry = broker.plan_reader().await;
    let worker = move || HandoffWorkerDeployment {
        pins: pins.clone(),
        approvals: reader.clone(),
        registry: registry.clone(),
        inventory: inventory.deployment(),
        resolver: &inventory.resolver,
        ready: session.history.handoff.as_ref().expect("broker-scheduled Ready"),
        outcome_writer: outcome_writer.clone(),
        installed_driver: session.driver.clone(),
        audience: trogon_nats::NatsToken::new("model-access").unwrap(),
        custody: custody.client(),
        release: ManagedRelease {
            bytes: bytes.clone(),
            lease: host::lease(),
            clock: Arc::new(FixedClock::new()),
            root: WorkspaceRoot::new("/workspace").unwrap(),
        },
        monitor,
        writer,
        team: &session.js,
        lease: lease.clone(),
        storage: turn::storage(session),
        turn_transport: None,
    };
    let revision = turn::revision(routes, &ready).await;
    let pinned = PinnedSessionTurn {
        expected: session.expected_turn.clone(),
        key: session.history.key.clone(),
        tenant: routes.tenant.to_string(),
        person: session.history.caller.to_string(),
        project: ready.identity().project_id().value.clone(),
        connection: ready.identity().primary().route.connection_id.value.clone(),
        revision: revision.as_u64(),
    };
    let review = PreissuedSessionReview {
        broker: VerifiedBrokerAccount::from_verified(routes.tenant.as_str()).unwrap(),
        peer: broker.requester(caller),
        client: broker.worker_client(caller).await,
        responder: broker.agent_client(caller).await,
        acp_prefix: prefix.to_owned(),
        revision,
        turn_id: uuid::Uuid::new_v4(),
    };
    (worker, review, upstream, pinned)
}
