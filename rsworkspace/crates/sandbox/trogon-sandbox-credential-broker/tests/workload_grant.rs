use std::error::Error;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use bytes::Bytes;
use serde_json::Value;
use trogon_key_management::test_support::InMemorySigningKeys;
use trogon_key_management::{AuthenticatedBinding, BindingVersion, KeyPurpose, KeyRef, ResourceId, ResourceTypeId};
use trogon_nats::test_support::CoreTestServer;
use trogon_sandbox_contract::{
    CredentialAuditEvent, CredentialError, TenantId, WorkloadGrantOutcome, WorkloadGrantRequest, WorkloadGrantResponse,
};
use trogon_sandbox_credential_broker::{
    BrokerService, CredentialBroker, InMemoryAuditLogger, InMemoryCredentialStore, InMemoryTokenStore, InProcessKey,
    ServiceError, WorkloadGrants,
};
use trogon_wag_issuer::{AgentSubject, GrantTarget, IssuerUrl, StaticGrantPolicy, WagIssuer};

const TRUST_DOMAIN: &str = "trogon.test";
const ISSUER: &str = "https://identity.trogon.test/issuers/acme";
const AS: &str = "https://auth.tickets.test/tenants/acme";
const RESOURCE: &str = "https://tickets.test/mcp";
const TRIAGE: &str = "sandbox.credentials.grant.acme.agent.triage-7";
const OTHER: &str = "sandbox.credentials.grant.acme.agent.billing-2";

/// A broker that signs acme's grants with an in-memory custody key. Only `triage-7` and `billing-2` have targets,
/// and only `triage-7` may reach `RESOURCE`.
fn broker() -> Result<(Arc<BrokerService>, Arc<InMemoryAuditLogger>), Box<dyn Error>> {
    let tenant = trogon_key_management::TenantId::new("acme")?;
    let binding = AuthenticatedBinding::new(
        tenant.clone(),
        ResourceTypeId::new("workload-grant-issuer")?,
        ResourceId::new("acme")?,
        KeyPurpose::new("grant-signing")?,
        BindingVersion::new(1)?,
    );
    let keys = InMemorySigningKeys::default();
    let key = KeyRef::new("acme-grants")?;
    keys.install_key(
        key.clone(),
        tenant,
        binding.purpose().clone(),
        SystemTime::now() - Duration::from_secs(60),
    )?;
    let mut policy = StaticGrantPolicy::default();
    policy.allow(
        AgentSubject::new(TRUST_DOMAIN, "acme", "triage-7")?,
        GrantTarget::new(RESOURCE, IssuerUrl::new(AS)?, vec!["tickets:write".into()]),
    );
    policy.allow(
        AgentSubject::new(TRUST_DOMAIN, "acme", "billing-2")?,
        GrantTarget::new("https://billing.test/mcp", IssuerUrl::new(AS)?, Vec::new()),
    );
    let issuer = WagIssuer::new(IssuerUrl::new(ISSUER)?, keys, key, binding, policy);
    let grants = WorkloadGrants::new(TRUST_DOMAIN).with_tenant(TenantId::new("acme")?, Arc::new(issuer));
    let audit = Arc::new(InMemoryAuditLogger::new());
    let kms = Arc::new(InProcessKey::from_bytes([3u8; 32]));
    let broker = CredentialBroker::new(
        Arc::new(InMemoryCredentialStore::new(kms)),
        Arc::new(InMemoryTokenStore::new()),
        audit.clone(),
    )
    .with_grants(grants);
    Ok((Arc::new(BrokerService::new(Arc::new(broker))), audit))
}

fn ask(resource: &str, audience: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    Ok(serde_json::to_vec(&WorkloadGrantRequest {
        resource: resource.to_string(),
        audience: audience.to_string(),
    })?)
}

fn granted(reply: &[u8]) -> Result<WorkloadGrantResponse, Box<dyn Error>> {
    match serde_json::from_slice(reply)? {
        WorkloadGrantOutcome::Ok(response) => Ok(response),
        WorkloadGrantOutcome::Err(error) => Err(error.to_string().into()),
    }
}

fn refused(reply: &[u8]) -> Result<CredentialError, Box<dyn Error>> {
    match serde_json::from_slice(reply)? {
        WorkloadGrantOutcome::Ok(_) => Err("the broker signed a grant it should have refused".into()),
        WorkloadGrantOutcome::Err(error) => Ok(error),
    }
}

fn claims(grant: &str) -> Result<Value, Box<dyn Error>> {
    let payload = grant.split('.').nth(1).ok_or("not a compact JWS")?;
    Ok(serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload)?)?)
}

#[tokio::test]
async fn a_bound_resource_gets_a_grant_for_the_agent_the_subject_names() -> Result<(), Box<dyn Error>> {
    let (service, audit) = broker()?;
    let response = granted(&service.grant(TRIAGE, &ask(RESOURCE, AS)?).await?)?;
    let claims = claims(response.grant.expose_secret())?;
    assert_eq!(claims["sub"], "wimse://trogon.test/tenants/acme/agents/triage-7");
    assert_eq!(claims["aud"], AS);
    assert_eq!(claims["iss"], ISSUER);
    assert_eq!(claims["scope"], "tickets:write");
    assert!(
        !format!("{response:?}").contains(response.grant.expose_secret()),
        "Debug never shows the grant"
    );
    let events = audit.events().await;
    assert!(matches!(
        events.as_slice(),
        [CredentialAuditEvent::GrantIssued { subject, resource, audience, .. }]
            if subject == "wimse://trogon.test/tenants/acme/agents/triage-7" && resource == RESOURCE && audience == AS
    ));
    Ok(())
}

#[tokio::test]
async fn a_resource_the_agent_is_not_bound_to_is_refused() -> Result<(), Box<dyn Error>> {
    let (service, audit) = broker()?;
    let error = refused(&service.grant(TRIAGE, &ask("https://billing.test/mcp", AS)?).await?)?;
    assert!(matches!(error, CredentialError::ScopeDenied { .. }), "{error:?}");
    let error = refused(
        &service
            .grant("sandbox.credentials.grant.globex.agent.triage-7", &ask(RESOURCE, AS)?)
            .await?,
    )?;
    assert!(
        matches!(error, CredentialError::ScopeDenied { .. }),
        "a tenant without an issuer gets nothing: {error:?}"
    );
    assert!(audit.events().await.is_empty());
    Ok(())
}

#[tokio::test]
async fn an_audience_other_than_the_pinned_server_is_refused() -> Result<(), Box<dyn Error>> {
    let (service, audit) = broker()?;
    let error = refused(&service.grant(TRIAGE, &ask(RESOURCE, "https://evil.test")?).await?)?;
    assert!(matches!(error, CredentialError::AudienceMismatch { .. }), "{error:?}");
    assert!(audit.events().await.is_empty());
    Ok(())
}

#[tokio::test]
async fn the_payload_cannot_name_another_agent() -> Result<(), Box<dyn Error>> {
    let (service, audit) = broker()?;
    let claiming = serde_json::to_vec(&serde_json::json!({
        "resource": "https://billing.test/mcp",
        "audience": AS,
        "agent": "billing-2",
    }))?;
    assert!(matches!(
        service.grant(TRIAGE, &claiming).await,
        Err(ServiceError::Decode(_))
    ));
    for subject in [
        "sandbox.credentials.grant.acme",
        "sandbox.credentials.grant.acme.service.triage-7",
        "sandbox.credentials.grant.acme.agent.triage-7.extra",
    ] {
        assert!(
            matches!(
                service.grant(subject, &ask(RESOURCE, AS)?).await,
                Err(ServiceError::MissingAgent)
            ),
            "{subject}"
        );
    }
    assert!(audit.events().await.is_empty());
    Ok(())
}

/// NATS, not the payload, authenticates the agent: its user may publish on its own grant subject only, so asking on
/// another agent's subject never reaches the broker.
#[tokio::test]
async fn an_agent_cannot_ask_on_another_agents_subject() -> Result<(), Box<dyn Error>> {
    let config = format!(
        r#"
authorization {{
  users = [
    {{ user: broker, password: broker, permissions: {{ subscribe: "sandbox.credentials.>", publish: "_INBOX.>" }} }}
    {{ user: triage, password: triage, permissions: {{ publish: "{TRIAGE}", subscribe: "_INBOX.>" }} }}
  ]
}}
"#
    );
    let server = CoreTestServer::start_with_config(&config).await;
    let connect = |user: &'static str| {
        async_nats::ConnectOptions::with_user_and_password(user.into(), user.into()).connect(server.address())
    };
    let (service, audit) = broker()?;
    let subscriptions = service.subscribe(connect("broker").await?).await?;
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let running = tokio::spawn(subscriptions.run(async move {
        let _ = stopped.await;
    }));
    let agent = connect("triage").await?;
    let request = |subject: &'static str, payload: Vec<u8>| {
        tokio::time::timeout(Duration::from_secs(2), agent.request(subject, Bytes::from(payload)))
    };

    let own = request(TRIAGE, ask(RESOURCE, AS)?).await??;
    let claims = claims(granted(&own.payload)?.grant.expose_secret())?;
    assert_eq!(claims["sub"], "wimse://trogon.test/tenants/acme/agents/triage-7");

    let other = request(OTHER, ask("https://billing.test/mcp", AS)?).await;
    assert!(
        !matches!(other, Ok(Ok(_))),
        "the server must refuse to deliver triage-7's request on billing-2's subject"
    );
    assert_eq!(audit.events().await.len(), 1, "only triage-7's own grant was signed");

    let _ = stop.send(());
    running.await?;
    Ok(())
}
