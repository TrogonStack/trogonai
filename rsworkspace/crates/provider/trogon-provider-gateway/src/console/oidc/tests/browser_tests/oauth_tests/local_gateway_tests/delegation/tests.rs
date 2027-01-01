use super::super::{Endpoint, NativeBrokerFixture, bus, connections, grants, issuance::Issuance, now};
use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use trogon_connector_relay::RelayConfirmationKey;

struct Identity {
    owner: SubjectPrincipal,
    registered: AtomicBool,
}

#[async_trait::async_trait]
impl GatewayIdentity for Identity {
    fn spiffe_id(&self) -> &str {
        "spiffe://test.example/gateway"
    }
    fn app_id(&self) -> &str {
        "application"
    }
    async fn verify(&self, owner: &SubjectPrincipal) -> Result<(), ()> {
        (owner == &self.owner && self.registered.load(Ordering::Acquire))
            .then_some(())
            .ok_or(())
    }
}

#[tokio::test]
#[ignore = "requires isolated Docker JetStream and OpenBao"]
async fn protected_gateway_grants_recheck_identity_owner_expiry_and_revocation() {
    trogon_std::tls::install_default_crypto_provider();
    let (_server, _, client) = bus().await;
    let js = jetstream::new(client);
    let tenant = TenantAccount::parse(&nkeys::KeyPair::new_account().public_key()).unwrap();
    let owner = SubjectPrincipal::from_tokens("person", "owner").unwrap();
    let foreign = SubjectPrincipal::from_tokens("person", "other").unwrap();
    let identity = Arc::new(Identity {
        owner: owner.clone(),
        registered: AtomicBool::new(true),
    });
    let id = Uuid::new_v4().to_string();
    let key = trogon_std::SecretString::new(Uuid::new_v4().to_string()).unwrap();
    let mut servers = Vec::new();
    let broker = Box::pin(NativeBrokerFixture::start_openrouter(
        &mut servers,
        tenant.as_str(),
        &id,
        key,
    ))
    .await;
    let mut seed = [0; 32];
    rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut seed);
    let signer = RelayConfirmationKey::from_seed(seed).unwrap();
    crate::test_gateway_history::provision(&js, false).await.unwrap();
    let runtime = connections(&js).await.unwrap();
    let mut route = Route {
        person: &owner,
        id: &id,
        granted_authority: broker.granted_authority(),
        endpoint: Endpoint::Key,
        durable: false,
        origin: "https://127.0.0.1:4443",
        signer: &signer,
        identity: identity.clone(),
    };
    let (_, grant, claim) = Box::pin(route.enroll(&js, &runtime, &broker, true)).await.unwrap();
    assert!(claim.is_none());
    let terms = &grant.terms;
    route.person = &foreign;
    assert!(
        Box::pin(open(&js, &tenant, &route, runtime.clone(), terms, true))
            .await
            .is_err()
    );
    route.person = &owner;
    let reader = Box::pin(open(&js, &tenant, &route, runtime.clone(), terms, false))
        .await
        .unwrap();
    assert!(reader.load(&subject()).await.unwrap().initialized().is_none());
    let reader = Box::pin(open(&js, &tenant, &route, runtime.clone(), terms, true))
        .await
        .unwrap();
    let until = now().unwrap() + 600;
    let issuer = Issuance::open(&js, runtime.clone(), &route, terms, reader.clone(), until, None)
        .await
        .unwrap();
    let history = grants(&js).await.unwrap();
    let id = types::ConnectionGrantId {
        value: Uuid::new_v4().to_string(),
    };
    assert!(
        history
            .load(&grant.resource_parent, &id.value)
            .await
            .unwrap()
            .present()
            .is_none()
    );
    assert!(Box::pin(issuer.issue(id.clone(), now().unwrap() - 1)).await.is_err());
    Box::pin(issuer.issue(id.clone(), now().unwrap() + 120)).await.unwrap();
    let active = history.load(&grant.resource_parent, &id.value).await.unwrap();
    let current = active.present().unwrap();
    issuer.validate(current).await.unwrap();
    let mut changed = current.clone();
    changed
        .terms
        .get_or_insert_default()
        .confirmation_key_thumbprint
        .get_or_insert_default()
        .value[0] ^= 1;
    assert!(issuer.validate(&changed).await.is_err());
    identity.registered.store(false, Ordering::Release);
    assert!(issuer.validate(current).await.is_err());
    assert!(
        Box::pin(issuer.renew(id.clone(), now().unwrap() + 180, active.stream_revision))
            .await
            .is_err()
    );
    identity.registered.store(true, Ordering::Release);
    Box::pin(issuer.renew(id.clone(), now().unwrap() + 180, active.stream_revision))
        .await
        .unwrap();
    let renewed = history.load(&grant.resource_parent, &id.value).await.unwrap();
    assert!(renewed.stream_revision > active.stream_revision);
    issuer.validate(renewed.present().unwrap()).await.unwrap();

    let context = AdminContext {
        namespace: AdminNamespace::Tenant(tenant.to_string()),
        principal: owner.id().as_str().into(),
    };
    let actor = Owner {
        context: context.clone(),
        identity,
        person: owner.clone(),
        runtime: runtime.clone(),
        project: terms.resource_parent.as_option().unwrap().clone(),
    };
    let writer = ConnectionPermissionWriter::new(
        js.clone(),
        js.get_stream("MODEL_PERMISSIONS").await.unwrap(),
        js.get_key_value("MODEL_PERMISSIONS_KEY").await.unwrap(),
        "modelpermissions.key",
        ConnectionPermissionAuthorities::new(actor.clone(), actor.clone(), actor, DenyProject),
    )
    .unwrap();
    let permission = reader.load(&subject()).await.unwrap();
    Box::pin(
        writer.clear(
            &context,
            CommandId::new(Uuid::new_v4()),
            permission.stream_revision,
            policy::ClearConnectionPermission {
                subject: subject().into(),
                resource_parent: policy::ConnectionPermissionParent {
                    subject: subject().into(),
                }
                .into(),
            },
        ),
    )
    .await
    .unwrap();
    assert!(issuer.validate(renewed.present().unwrap()).await.is_err());
    let new_id = types::ConnectionGrantId {
        value: Uuid::new_v4().to_string(),
    };
    assert!(Box::pin(issuer.issue(new_id, now().unwrap() + 120)).await.is_err());
    let restored = Box::pin(open(&js, &tenant, &route, runtime, terms, false))
        .await
        .unwrap();
    assert!(restored.load(&subject()).await.unwrap().permits().is_empty());
    broker.stop().await;
}
