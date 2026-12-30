//! Prepare one journaled registry handoff worker from live approvals and
//! measured guest release bytes. Does not compile or bind the guest.

use std::sync::Arc;

use trogon_session_plan::ModelSelectionRuntime;
use trogon_team_nats::VerifiedBrokerAccount;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_session::layout::WorkspaceRoot;

use super::super::grants::harness::{host, turn};
use super::approvals;
use super::plan;
use super::*;
use crate::provider_connection::monitored_session_writer::{JournaledHandoffWorker, ManagedHandoffHost};
use crate::provider_connection::session_rpc::{ManagedRelease, PreissuedSessionReview, RegistryAssignmentPins};
use crate::provider_connection::validation::session::{ApprovalLease, AttemptApprovals, SupervisedSessionScope};

/// Issue approvals, reopen the live registry plan, and assemble journaled
/// worker inputs with independent monitor/writer connections and measured
/// release bytes. Installation stays with the journaled pair entry point.
pub(super) async fn prepare<'a>(
    session: &'a ManagedSession,
    routes: &Arc<Routes>,
    broker: &'a Broker,
    custody: &SessionCustody,
    model: &str,
    caller: &str,
    prefix: &str,
) -> (
    JournaledHandoffWorker<'a, ModelSelectionRuntime, ApprovalLease>,
    PreissuedSessionReview,
    Upstream,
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
    let js = broker.plan_reader().await;
    let registry_plan = reader
        .reopen_registry_plan(
            &js,
            &pins,
            &outcome_writer,
            &inventory.deployment(),
            &inventory.resolver,
        )
        .await
        .unwrap();
    let row = super::super::super::super::provider_wire::ProviderWire::for_driver(&policy.driver);
    let (upstream, transport) = Upstream::prepare(row).await.unwrap();
    let (monitor, writer, lease) = broker.leases.as_ref().unwrap().writer_inputs();
    let path = crate::guest_artifacts::required_component("trogonai-durable-bound-embed.wasm");
    let bytes = std::fs::read(path).unwrap();
    let release = ManagedRelease {
        bytes: Arc::from(bytes),
        lease: host::lease(),
        clock: Arc::new(FixedClock::new()),
        root: WorkspaceRoot::new("/workspace").unwrap(),
    };
    let turn_host = ManagedHandoffHost {
        outcome_writer,
        installed_driver: session.driver.clone(),
        audience: trogon_nats::NatsToken::new("model-access").unwrap(),
        supervisor: session.supervisor.clone(),
        custody: custody.client(),
    };
    let worker = JournaledHandoffWorker {
        pins,
        approvals: reader,
        plan: registry_plan,
        host: turn_host,
        release,
        monitor,
        writer,
        team: &session.js,
        lease,
        storage: turn::storage(session),
        #[cfg(test)]
        turn_transport: Some(transport),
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
