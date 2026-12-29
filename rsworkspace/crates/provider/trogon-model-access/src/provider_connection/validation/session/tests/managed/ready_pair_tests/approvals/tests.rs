use super::*;

#[tokio::test]
async fn stalled_approval_store_ends_the_watch_even_when_the_record_survives() {
    let broker = Broker::start().await;
    let tenant = TenantAccount::parse(&broker.account_id).unwrap();
    let js = async_nats::jetstream::new(broker.service().await);
    provision(&js, &tenant).await;
    let issuer = AttemptApprovals::open(&broker.launch_issuer().await, tenant.clone())
        .await
        .unwrap();
    let reader = AttemptApprovals::open(&broker.approval_reader().await, tenant.clone())
        .await
        .unwrap();
    let pins = ReadyLaunch {
        tenant,
        key: trogon_session_store::SessionKey::new(trogon_nats::NatsToken::new("workspace").unwrap(), "session")
            .unwrap(),
        attempt: "first".into(),
        execution_subject: "supervisor".into(),
        start_digest: [1; 32],
        host_artifact_digest: [2; 32],
        supervisor_artifact_digest: [3; 32],
        product_artifact_digest: [4; 32],
        adapter_artifact_digest: [5; 32],
        supervisor_key: ed25519_dalek::SigningKey::generate(&mut rand_core::OsRng).verifying_key(),
        confirmation_key: ed25519_dalek::SigningKey::generate(&mut rand_core::OsRng).verifying_key(),
    };
    let revision = issuer.approve_launch(&pins, expiry()).await.unwrap();
    let mut old = reader.watch_launch(pins.clone()).await.unwrap();
    assert!(*old.live.borrow());
    broker
        .server
        .stall_until(std::time::Duration::from_secs(8), async {
            let _ = old.live.changed().await;
        })
        .await;
    assert!(!*old.live.borrow());
    let fresh = reader.watch_launch(pins.clone()).await.unwrap();
    assert!(*fresh.live.borrow());
    assert!(!old.live.same_channel(&fresh.live));
    assert!(!*old.live.borrow());
    issuer.revoke_launch(&pins, revision).await.unwrap();
}
