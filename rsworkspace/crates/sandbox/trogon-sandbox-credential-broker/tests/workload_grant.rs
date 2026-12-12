use std::error::Error;
use std::num::NonZeroU64;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use bytes::Bytes;
use jsonwebtoken::{Algorithm, EncodingKey, crypto};
use p256::ecdsa::SigningKey;
use p256::pkcs8::EncodePrivateKey;
use rand_core::RngCore;
use serde_json::{Value, json};
use spiffe::TrustDomain;
use trogon_key_management::test_support::InMemorySigningKeys;
use trogon_key_management::{AuthenticatedBinding, BindingVersion, KeyPurpose, KeyRef, ResourceId, ResourceTypeId};
use trogon_nats::NatsAuth;
use trogon_nats::test_support::{CoreTestServer, TlsTestServer};
use trogon_sandbox_contract::{
    CredentialAuditEvent, CredentialError, TenantId, WORKLOAD_IDENTITY_HEADER, WorkloadGrantOutcome,
    WorkloadGrantRequest, WorkloadGrantResponse,
};
use trogon_sandbox_credential_broker::{
    BrokerService, CredentialBroker, InMemoryAuditLogger, InMemoryCredentialStore, InMemoryTokenStore, InProcessKey,
    ServiceError, WorkloadAttestation, WorkloadGrants,
};
use trogon_wag_issuer::{AgentSubject, GrantTarget, IssuerUrl, StaticGrantPolicy, WagIssuer};
use trogon_workload_identity::{
    ConfidentialHop, JwtAudience, JwtBundle, JwtBundleSet, JwtBundleSource, RegistrationBinding, RegistrationSet,
    WorkloadRole,
};

const TRUST_DOMAIN: &str = "trogon.test";
const ISSUER: &str = "https://identity.trogon.test/issuers/acme";
const AS: &str = "https://auth.tickets.test/tenants/acme";
const RESOURCE: &str = "https://tickets.test/mcp";
const TRIAGE: &str = "sandbox.credentials.grant.acme.agent.triage-7";
const OTHER: &str = "sandbox.credentials.grant.acme.agent.billing-2";
const BROKER_ID: &str = "spiffe://trogon.test/credential-broker";
const TRIAGE_ID: &str = "spiffe://trogon.test/acme/agents/triage-7";
const BILLING_ID: &str = "spiffe://trogon.test/acme/agents/billing-2";
const GLOBEX_TRIAGE_ID: &str = "spiffe://trogon.test/globex/agents/triage-7";

/// A SPIRE JWT authority: it signs JWT-SVIDs the way a SPIRE agent mints them for an entry registered with
/// `jwt_svid_include_jti`.
struct Spire {
    kid: &'static str,
    key: SigningKey,
}

impl Spire {
    fn new(kid: &'static str) -> Self {
        Self {
            kid,
            key: SigningKey::random(&mut rand_core::OsRng),
        }
    }

    fn jwks(&self) -> Result<String, Box<dyn Error>> {
        let point = self.key.verifying_key().to_encoded_point(false);
        Ok(json!({"keys": [{
            "kty": "EC", "use": "jwt-svid", "kid": self.kid, "crv": "P-256",
            "x": URL_SAFE_NO_PAD.encode(point.x().ok_or("an uncompressed point")?),
            "y": URL_SAFE_NO_PAD.encode(point.y().ok_or("an uncompressed point")?),
        }]})
        .to_string())
    }

    fn sign(&self, claims: &Value) -> Result<String, Box<dyn Error>> {
        let header = json!({"alg": "ES256", "typ": "JWT", "kid": self.kid});
        let input = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(header.to_string()),
            URL_SAFE_NO_PAD.encode(claims.to_string())
        );
        let key = EncodingKey::from_ec_der(self.key.to_pkcs8_der()?.as_bytes());
        Ok(format!(
            "{input}.{}",
            crypto::sign(input.as_bytes(), &key, Algorithm::ES256)?
        ))
    }

    /// Claims of a fresh JWT-SVID for `spiffe_id`, addressed to the broker and valid for 30 seconds.
    fn claims(spiffe_id: &str) -> Result<Value, Box<dyn Error>> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        Ok(json!({
            "sub": spiffe_id,
            "aud": [BROKER_ID],
            "exp": now + 30,
            "iat": now,
            "jti": format!("{:016x}", rand_core::OsRng.next_u64()),
        }))
    }

    fn svid(&self, spiffe_id: &str) -> Result<String, Box<dyn Error>> {
        self.sign(&Self::claims(spiffe_id)?)
    }
}

fn binding(spiffe_id: &str, tenant: &str, agent: &str) -> Result<RegistrationBinding, Box<dyn Error>> {
    Ok(RegistrationBinding::new(
        spiffe_id,
        tenant,
        "tickets",
        WorkloadRole::Agent,
        Some(agent),
    )?)
}

/// Trusts `spire`'s keys and registers acme's `triage-7` and `billing-2`, and globex's own `triage-7`.
fn attestation(spire: &Spire) -> Result<WorkloadAttestation, Box<dyn Error>> {
    let bundle = JwtBundle::from_jwks(TrustDomain::new(TRUST_DOMAIN)?, &spire.jwks()?)?;
    let bundles = JwtBundleSource::static_for_tests(JwtBundleSet::new().with_bundle(bundle)?)?;
    let one = NonZeroU64::MIN;
    let registrations = RegistrationSet::new(
        one,
        one,
        one,
        SystemTime::now() + Duration::from_secs(3600),
        vec![
            binding(TRIAGE_ID, "acme", "triage-7")?,
            binding(BILLING_ID, "acme", "billing-2")?,
            binding(GLOBEX_TRIAGE_ID, "globex", "triage-7")?,
        ],
        Vec::new(),
    )?;
    Ok(WorkloadAttestation::new(
        JwtAudience::new(BROKER_ID)?,
        bundles,
        registrations,
    )?)
}

fn tls() -> Option<ConfidentialHop> {
    ConfidentialHop::nats_tls_required(true)
}

/// A broker that signs acme's grants with an in-memory custody key for callers `spire` attests. Only `triage-7` and
/// `billing-2` have targets, and only `triage-7` may reach `RESOURCE`.
fn broker(spire: &Spire) -> Result<(Arc<BrokerService>, Arc<InMemoryAuditLogger>), Box<dyn Error>> {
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
    let grants =
        WorkloadGrants::new(TRUST_DOMAIN, attestation(spire)?).with_tenant(TenantId::new("acme")?, Arc::new(issuer));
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
    let spire = Spire::new("spire-1");
    let (service, audit) = broker(&spire)?;
    let svid = spire.svid(TRIAGE_ID)?;
    let response = granted(
        &service
            .grant(TRIAGE, &ask(RESOURCE, AS)?, Some(&svid), tls().as_ref())
            .await?,
    )?;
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
    let spire = Spire::new("spire-1");
    let (service, audit) = broker(&spire)?;
    let svid = spire.svid(TRIAGE_ID)?;
    let error = refused(
        &service
            .grant(
                TRIAGE,
                &ask("https://billing.test/mcp", AS)?,
                Some(&svid),
                tls().as_ref(),
            )
            .await?,
    )?;
    assert!(matches!(error, CredentialError::ScopeDenied { .. }), "{error:?}");
    let svid = spire.svid(GLOBEX_TRIAGE_ID)?;
    let error = refused(
        &service
            .grant(
                "sandbox.credentials.grant.globex.agent.triage-7",
                &ask(RESOURCE, AS)?,
                Some(&svid),
                tls().as_ref(),
            )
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
    let spire = Spire::new("spire-1");
    let (service, audit) = broker(&spire)?;
    let svid = spire.svid(TRIAGE_ID)?;
    let error = refused(
        &service
            .grant(
                TRIAGE,
                &ask(RESOURCE, "https://evil.test")?,
                Some(&svid),
                tls().as_ref(),
            )
            .await?,
    )?;
    assert!(matches!(error, CredentialError::AudienceMismatch { .. }), "{error:?}");
    assert!(audit.events().await.is_empty());
    Ok(())
}

#[tokio::test]
async fn the_payload_cannot_name_another_agent() -> Result<(), Box<dyn Error>> {
    let spire = Spire::new("spire-1");
    let (service, audit) = broker(&spire)?;
    let svid = spire.svid(TRIAGE_ID)?;
    let claiming = serde_json::to_vec(&serde_json::json!({
        "resource": "https://billing.test/mcp",
        "audience": AS,
        "agent": "billing-2",
    }))?;
    assert!(matches!(
        service.grant(TRIAGE, &claiming, Some(&svid), tls().as_ref()).await,
        Err(ServiceError::Decode(_))
    ));
    for subject in [
        "sandbox.credentials.grant.acme",
        "sandbox.credentials.grant.acme.service.triage-7",
        "sandbox.credentials.grant.acme.agent.triage-7.extra",
    ] {
        assert!(
            matches!(
                service
                    .grant(subject, &ask(RESOURCE, AS)?, Some(&svid), tls().as_ref())
                    .await,
                Err(ServiceError::MissingAgent)
            ),
            "{subject}"
        );
    }
    assert!(audit.events().await.is_empty());
    Ok(())
}

/// Asks for `RESOURCE` on `TRIAGE`'s subject with each identity and returns the refusal.
async fn refusal(
    service: &BrokerService,
    identity: Option<&str>,
    hop: Option<&ConfidentialHop>,
) -> Result<String, Box<dyn Error>> {
    match refused(&service.grant(TRIAGE, &ask(RESOURCE, AS)?, identity, hop).await?)? {
        CredentialError::ScopeDenied { message } => Ok(message),
        other => Err(format!("expected a scope refusal, got {other:?}").into()),
    }
}

#[tokio::test]
async fn a_caller_without_a_valid_spire_identity_for_the_subjects_agent_is_refused() -> Result<(), Box<dyn Error>> {
    let spire = Spire::new("spire-1");
    let (service, audit) = broker(&spire)?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let with = |change: &dyn Fn(&mut Value)| -> Result<String, Box<dyn Error>> {
        let mut claims = Spire::claims(TRIAGE_ID)?;
        change(&mut claims);
        spire.sign(&claims)
    };
    let cases: Vec<(&str, Option<String>, Option<ConfidentialHop>, &str)> = vec![
        ("missing header", None, tls(), "no workload identity"),
        (
            "plaintext NATS",
            Some(spire.svid(TRIAGE_ID)?),
            None,
            "does not require TLS",
        ),
        (
            "wrong audience",
            Some(with(&|c| c["aud"] = json!(["spiffe://trogon.test/somewhere-else"]))?),
            tls(),
            "audience",
        ),
        (
            "several audiences",
            Some(with(&|c| c["aud"] = json!([BROKER_ID, "spiffe://trogon.test/other"]))?),
            tls(),
            "audience",
        ),
        (
            "expired",
            Some(with(&|c| c["exp"] = json!(now - 60))?),
            tls(),
            "expired",
        ),
        (
            "lives longer than a minute",
            Some(with(&|c| c["exp"] = json!(now + 600))?),
            tls(),
            "lifetime",
        ),
        (
            "signed by another authority",
            Some(Spire::new("spire-1").svid(TRIAGE_ID)?),
            tls(),
            "signature",
        ),
        (
            "unknown SPIFFE ID",
            Some(spire.svid("spiffe://trogon.test/acme/agents/stranger")?),
            tls(),
            "is not registered as agent triage-7 of tenant acme",
        ),
        (
            "another agent's identity",
            Some(spire.svid(BILLING_ID)?),
            tls(),
            "is not registered as agent triage-7 of tenant acme",
        ),
        (
            "same agent name in another tenant",
            Some(spire.svid(GLOBEX_TRIAGE_ID)?),
            tls(),
            "is not registered as agent triage-7 of tenant acme",
        ),
        (
            "no jti",
            Some(with(&|c| {
                c.as_object_mut().map(|claims| claims.remove("jti"));
            })?),
            tls(),
            "no jti",
        ),
    ];
    for (case, identity, hop, expected) in cases {
        let message = refusal(&service, identity.as_deref(), hop.as_ref()).await?;
        assert!(message.contains(expected), "{case}: {message}");
    }
    assert!(audit.events().await.is_empty(), "nothing was signed");
    Ok(())
}

#[tokio::test]
async fn a_spire_identity_is_accepted_once() -> Result<(), Box<dyn Error>> {
    let spire = Spire::new("spire-1");
    let (service, audit) = broker(&spire)?;
    let svid = spire.svid(TRIAGE_ID)?;
    granted(
        &service
            .grant(TRIAGE, &ask(RESOURCE, AS)?, Some(&svid), tls().as_ref())
            .await?,
    )?;
    let message = refusal(&service, Some(&svid), tls().as_ref()).await?;
    assert!(message.contains("already used"), "{message}");
    granted(
        &service
            .grant(
                TRIAGE,
                &ask(RESOURCE, AS)?,
                Some(&spire.svid(TRIAGE_ID)?),
                tls().as_ref(),
            )
            .await?,
    )?;
    assert_eq!(
        audit.events().await.len(),
        2,
        "the fresh token was signed for, the replay was not"
    );
    Ok(())
}

#[tokio::test]
async fn a_broker_without_grants_signs_nothing() -> Result<(), Box<dyn Error>> {
    let spire = Spire::new("spire-1");
    let kms = Arc::new(InProcessKey::from_bytes([3u8; 32]));
    let broker = CredentialBroker::new(
        Arc::new(InMemoryCredentialStore::new(kms)),
        Arc::new(InMemoryTokenStore::new()),
        Arc::new(InMemoryAuditLogger::new()),
    );
    let service = BrokerService::new(Arc::new(broker));
    let message = refusal(&service, Some(&spire.svid(TRIAGE_ID)?), tls().as_ref()).await?;
    assert!(message.contains("signs no grants"), "{message}");
    Ok(())
}

const NATS_USERS: &str = r#"
authorization {
  users = [
    { user: broker, password: broker, permissions: { subscribe: "sandbox.credentials.>", publish: "_INBOX.>" } }
    { user: triage, password: triage, permissions: { publish: "sandbox.credentials.grant.acme.agent.triage-7", subscribe: "_INBOX.>" } }
  ]
}
"#;

fn user(name: &str) -> Result<NatsAuth, Box<dyn Error>> {
    Ok(NatsAuth::UserPassword {
        user: name.to_owned(),
        password: trogon_nats::CredentialValue::parse(name).ok_or("a literal password")?,
    })
}

/// Both checks hold over a real NATS server that requires TLS: the agent's user may publish on its own grant subject
/// only, so asking on another agent's subject never reaches the broker, and its own request is signed only with its
/// JWT-SVID in the header.
#[tokio::test]
async fn an_agent_cannot_ask_on_another_agents_subject() -> Result<(), Box<dyn Error>> {
    let server = TlsTestServer::start_with_configuration(NATS_USERS).await;
    let spire = Spire::new("spire-1");
    let (service, audit) = broker(&spire)?;
    let broker_client = server
        .connect_options(user("broker")?)
        .await?
        .connect(server.address())
        .await?;
    let subscriptions = service.subscribe(broker_client).await?;
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let running = tokio::spawn(subscriptions.run(async move {
        let _ = stopped.await;
    }));
    let agent = server
        .connect_options(user("triage")?)
        .await?
        .connect(server.address())
        .await?;
    let request = |subject: &'static str, payload: Vec<u8>, svid: Option<String>| {
        let mut headers = async_nats::HeaderMap::new();
        if let Some(svid) = svid {
            headers.insert(WORKLOAD_IDENTITY_HEADER, svid.as_str());
        }
        tokio::time::timeout(
            Duration::from_secs(2),
            agent.request_with_headers(subject, headers, Bytes::from(payload)),
        )
    };

    let bare = request(TRIAGE, ask(RESOURCE, AS)?, None).await??;
    assert!(matches!(refused(&bare.payload)?, CredentialError::ScopeDenied { .. }));

    let own = request(TRIAGE, ask(RESOURCE, AS)?, Some(spire.svid(TRIAGE_ID)?)).await??;
    let claims = claims(granted(&own.payload)?.grant.expose_secret())?;
    assert_eq!(claims["sub"], "wimse://trogon.test/tenants/acme/agents/triage-7");

    let other = request(
        OTHER,
        ask("https://billing.test/mcp", AS)?,
        Some(spire.svid(BILLING_ID)?),
    )
    .await;
    assert!(
        !matches!(other, Ok(Ok(_))),
        "the server must refuse to deliver triage-7's request on billing-2's subject"
    );
    assert_eq!(audit.events().await.len(), 1, "only triage-7's own grant was signed");

    let _ = stop.send(());
    running.await?;
    Ok(())
}

/// A server that lets clients in without TLS carries the JWT-SVID in the clear, so the broker refuses every grant
/// it receives through one.
#[tokio::test]
async fn a_plaintext_nats_server_gets_no_grants() -> Result<(), Box<dyn Error>> {
    let server = CoreTestServer::start_with_config(NATS_USERS).await;
    let connect = |user: &'static str| {
        async_nats::ConnectOptions::with_user_and_password(user.into(), user.into()).connect(server.address())
    };
    let spire = Spire::new("spire-1");
    let (service, audit) = broker(&spire)?;
    let subscriptions = service.subscribe(connect("broker").await?).await?;
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let running = tokio::spawn(subscriptions.run(async move {
        let _ = stopped.await;
    }));
    let agent = connect("triage").await?;
    let mut headers = async_nats::HeaderMap::new();
    headers.insert(WORKLOAD_IDENTITY_HEADER, spire.svid(TRIAGE_ID)?.as_str());
    let reply = tokio::time::timeout(
        Duration::from_secs(2),
        agent.request_with_headers(TRIAGE, headers, Bytes::from(ask(RESOURCE, AS)?)),
    )
    .await??;
    let error = refused(&reply.payload)?;
    assert!(
        matches!(&error, CredentialError::ScopeDenied { message } if message.contains("does not require TLS")),
        "{error:?}"
    );
    assert!(audit.events().await.is_empty());

    let _ = stop.send(());
    running.await?;
    Ok(())
}

/// The TLS check follows the connection: once the broker's client fails over from a server that requires TLS to
/// one that does not, it refuses grants arriving there, though it subscribed while TLS was required.
#[tokio::test(flavor = "multi_thread")]
async fn a_failover_to_a_plaintext_server_gets_no_grants() -> Result<(), Box<dyn Error>> {
    let tls = TlsTestServer::start_with_configuration(NATS_USERS).await;
    let plaintext = CoreTestServer::start_with_config(NATS_USERS).await;
    let spire = Spire::new("spire-1");
    let (service, audit) = broker(&spire)?;
    trogon_std::tls::install_default_crypto_provider();
    let broker_client = async_nats::ConnectOptions::with_user_and_password("broker".into(), "broker".into())
        .add_root_certificates(tls.ca())
        .tls_optional()
        .retain_servers_order()
        .ignore_discovered_servers()
        .reconnect_delay_callback(|_| Duration::from_millis(50))
        .connect(vec![tls.address(), plaintext.address()])
        .await?;
    assert!(broker_client.server_info().tls_required);
    let subscriptions = service.subscribe(broker_client.clone()).await?;
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let running = tokio::spawn(subscriptions.run(async move {
        let _ = stopped.await;
    }));

    drop(tls);
    tokio::time::timeout(Duration::from_secs(30), async {
        while broker_client.server_info().tls_required {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await?;
    broker_client.flush().await?;

    let agent = async_nats::ConnectOptions::with_user_and_password("triage".into(), "triage".into())
        .connect(plaintext.address())
        .await?;
    let mut headers = async_nats::HeaderMap::new();
    headers.insert(WORKLOAD_IDENTITY_HEADER, spire.svid(TRIAGE_ID)?.as_str());
    let reply = tokio::time::timeout(
        Duration::from_secs(2),
        agent.request_with_headers(TRIAGE, headers, Bytes::from(ask(RESOURCE, AS)?)),
    )
    .await??;
    let error = refused(&reply.payload)?;
    assert!(
        matches!(&error, CredentialError::ScopeDenied { message } if message.contains("does not require TLS")),
        "{error:?}"
    );
    assert!(audit.events().await.is_empty());

    let _ = stop.send(());
    running.await?;
    Ok(())
}
