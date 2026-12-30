use std::time::Duration;

use ed25519_dalek::SigningKey;
use nkeys::KeyPair;
use rand_core::OsRng;
use trogon_identity_types::SubjectPrincipal;
use trogon_nats::NatsToken;
use trogon_session_plan::{ScopedSessionSource, wire::plan::ModelDriverRef};
use trogon_session_store::{CreateAdmission, SessionAdmission, SessionKey};

use super::super::{Endpoint, JetStreamTestServer, provider_wire::ProviderWire, validator_registration};
use super::*;
use crate::provider_connection::validation::session::{
    AttemptApprovals, GrantError, PrimaryAccessPins, ReadyLaunch, RegistryAssignmentPins, SourceAccessPins,
    SupervisedSessionScope, TenantAccount, approval_stream_config,
};

const FAR_FUTURE_MS: u64 = 4_102_444_800_000;
const LIVE_TIMEOUT: Duration = Duration::from_secs(5);

fn managed_route() -> plan::ResolvedModelRoute {
    let row = ProviderWire(Endpoint::OpenAi);
    let registration = validator_registration(Endpoint::OpenAi, &"A".repeat(43));
    serde_json::from_value(json!({
        "protocol": row.protocol(),
        "providerModel": {"value": row.model()},
        "connectionId":registration.id.as_option().unwrap(),
        "connectionConfigurationDigest":registration.configuration_digest.as_option().unwrap(),
        "credentialBindingId":registration.initial_binding.id.as_option().unwrap(),
        "credentialConfigurationDigest":registration.initial_binding.configuration_digest.as_option().unwrap(),
        "catalogPin": registration.configuration.allowed_models[0].catalog_pin.as_option().unwrap()
    }))
    .unwrap()
}

#[tokio::test]
async fn reopening_requires_existing_stores_exact_project_and_retained_policy() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let route = managed_route();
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

#[tokio::test]
async fn attempt_approvals_reopen_registry_plan_under_live_primary() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    js.create_stream(approval_stream_config(&tenant)).await.unwrap();
    let approvals = AttemptApprovals::open(&js, tenant.clone()).await.unwrap();

    let route = managed_route();
    let (_publisher, policy) = tokio::sync::watch::channel(true);
    let (owners, command, ..) = Box::pin(managed_named(
        &js,
        "project",
        route,
        "session",
        "agent",
        ExpectedTurn::default(),
        policy,
    ))
    .await;
    let inventory = &owners.inventory;
    let deployment = inventory.deployment();
    let resolver = &inventory.resolver;
    let route = resolver.route();
    let assignment = assignment_pins(
        &tenant,
        &inventory.key,
        inventory.plan_digest,
        route.provider_model.value.clone(),
        route.driver.as_option().expect("managed route driver").clone(),
    );
    let mut wrong_driver = assignment.clone();
    wrong_driver.access.driver.version = Some("wrong".into());
    let mut wrong_model = assignment.clone();
    wrong_model.access.model.push_str("-different");
    for (pins, writer) in [
        (&assignment, launch_owner()),
        (&wrong_driver, outcome_writer()),
        (&wrong_model, outcome_writer()),
    ] {
        assert!(matches!(
            approvals
                .reopen_registry_plan(&js, pins, &writer, &deployment, resolver)
                .await,
            Err(GrantError::Denied)
        ));
    }
    let revision = approvals
        .approve_primary(&assignment.access, FAR_FUTURE_MS)
        .await
        .unwrap();

    let mut mismatched = deployment.clone();
    mismatched.plan_digest[0] ^= 1;
    mismatched.artifacts = AgentConfigurationArtifactStoreConfig::new("MISSING", "missing.artifacts", 1).unwrap();
    assert!(matches!(
        approvals
            .reopen_registry_plan(&js, &assignment, &outcome_writer(), &mismatched, resolver)
            .await,
        Err(GrantError::Denied)
    ));
    assert!(js.get_stream("MISSING").await.is_err());

    let reopened = approvals
        .reopen_registry_plan(&js, &assignment, &outcome_writer(), &deployment, resolver)
        .await
        .unwrap();
    assert_eq!(reopened.key(), &deployment.key);
    assert_eq!(reopened.plan_digest(), &deployment.plan_digest);

    let source = ScopedSessionSource::new(
        deployment.key.clone(),
        [(launch_owner(), owners.retained.as_ref().clone())],
    )
    .unwrap();
    let admission = trogon_session_plan::ManagedPlanAdmission::new(
        RegisteredPlanDecoder::managed_primary_contract(),
        Arc::new(reopened.with_source(source).unwrap()),
    )
    .unwrap();
    let caller = launch_owner();
    let bytes = command.encode_to_vec();
    let create = || CreateAdmission {
        caller: &caller,
        key: &deployment.key,
        command: &command,
        original_command: &bytes,
    };
    let lease = admission.authorize_create(create()).await.unwrap();
    approvals.revoke_primary(&assignment.access, revision).await.unwrap();
    tokio::time::timeout(LIVE_TIMEOUT, lease.withdrawn()).await.unwrap();
    assert!(lease.require_live().is_err());
    assert!(matches!(
        admission.authorize_create(create()).await,
        Err(PlanError::AuthorityWithdrawn)
    ));
    assert!(matches!(
        approvals
            .reopen_registry_plan(&js, &assignment, &outcome_writer(), &deployment, resolver)
            .await,
        Err(GrantError::Revoked)
    ));
}

fn assignment_pins(
    tenant: &TenantAccount,
    key: &SessionKey,
    plan_digest: [u8; 32],
    model: String,
    driver: ModelDriverRef,
) -> RegistryAssignmentPins {
    let launch = ReadyLaunch {
        tenant: tenant.clone(),
        key: key.clone(),
        attempt: ATTEMPT_ID.into(),
        execution_subject: REMOTE_SUBJECT.into(),
        start_digest: [1; 32],
        host_artifact_digest: [2; 32],
        supervisor_artifact_digest: [3; 32],
        product_artifact_digest: [4; 32],
        adapter_artifact_digest: [5; 32],
        supervisor_key: SigningKey::generate(&mut OsRng).verifying_key(),
        confirmation_key: SigningKey::generate(&mut OsRng).verifying_key(),
    };
    let access = PrimaryAccessPins {
        tenant: tenant.clone(),
        key: key.clone(),
        attempt: launch.attempt.clone(),
        reader: SubjectPrincipal::from_tokens("person", "fixture").unwrap(),
        audience: NatsToken::new("model-access").unwrap(),
        plan_digest,
        model,
        driver,
    };
    let executor = SourceAccessPins {
        tenant: tenant.clone(),
        key: key.clone(),
        grant_id: NatsToken::new("executor").unwrap(),
        caller: launch_owner(),
        plan_digest,
    };
    let reader = SourceAccessPins {
        grant_id: NatsToken::new("caller").unwrap(),
        caller: access.reader.clone(),
        ..executor.clone()
    };
    let outcome = SourceAccessPins {
        grant_id: NatsToken::new("outcome").unwrap(),
        caller: outcome_writer(),
        ..executor.clone()
    };
    RegistryAssignmentPins {
        scope: SupervisedSessionScope {
            tenant: tenant.clone(),
            key: key.clone(),
            caller: launch_owner(),
        },
        launch,
        access,
        sources: [executor, reader, outcome],
    }
}
