use super::super::{Endpoint, JetStreamTestServer, provider_wire::ProviderWire, validator_registration};
use super::*;
use trogon_session_plan::ScopedSessionSource;

#[tokio::test]
async fn reopening_requires_existing_stores_exact_project_and_retained_policy() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let row = ProviderWire(Endpoint::OpenAi);
    let registration = validator_registration(Endpoint::OpenAi, &"A".repeat(43));
    let route = serde_json::from_value(json!({
        "protocol": row.protocol(),
        "providerModel": {"value": row.model()},
        "catalogPin": registration.configuration.allowed_models[0].catalog_pin.as_option().unwrap()
    }))
    .unwrap();
    let (publisher, policy) = tokio::sync::watch::channel(true);
    let (owners, ..) = Box::pin(managed_named(
        &js,
        "project",
        route,
        "session",
        "agent",
        ExpectedTurn::default(),
        policy.clone(),
    ))
    .await;
    let inventory = &owners.inventory;
    let pins = inventory.deployment();
    let lease = || ApprovalLease::acquire(&policy, inventory.deadline);
    let resolver = &inventory.resolver;
    let other =
        ManagedPrimaryResolver::new("another-project", resolver.revision().clone(), resolver.route().clone()).unwrap();
    assert!(matches!(
        RegistryReadyPlan::open(&js, &pins, &other, lease()).await,
        Err(PlanError::OriginalSourceMismatch)
    ));
    let mut missing = pins.clone();
    missing.artifacts = AgentConfigurationArtifactStoreConfig::new("MISSING", "missing.artifacts", 1).unwrap();
    assert!(matches!(
        RegistryReadyPlan::open(&js, &missing, resolver, lease()).await,
        Err(PlanError::SourceUnavailable)
    ));
    assert!(js.get_stream("MISSING").await.is_err());
    let mut expired = pins.clone();
    expired.revision_deadline = Instant::now();
    assert!(matches!(
        RegistryReadyPlan::open(&js, &expired, resolver, lease()).await,
        Err(PlanError::AuthorityWithdrawn)
    ));

    let reopened = RegistryReadyPlan::open(&js, &pins, resolver, lease()).await.unwrap();
    assert_eq!(reopened.key(), &pins.key);
    assert_eq!(reopened.plan_digest(), &pins.plan_digest);
    let source =
        ScopedSessionSource::new(pins.key.clone(), [(launch_owner(), owners.retained.as_ref().clone())]).unwrap();
    publisher.send_replace(false);
    assert!(matches!(
        reopened.with_source(source),
        Err(PlanError::AuthorityWithdrawn)
    ));
    // The withdrawn policy must fail even before a missing store is read.
    assert!(matches!(
        RegistryReadyPlan::open(&js, &missing, resolver, lease()).await,
        Err(PlanError::AuthorityWithdrawn)
    ));
}
