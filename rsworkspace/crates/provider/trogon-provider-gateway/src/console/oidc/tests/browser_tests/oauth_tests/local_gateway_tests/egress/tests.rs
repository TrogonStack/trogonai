use super::*;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_policy_eval::egress_history::ChangeEgressHistory;
use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::{
    ClearEgressPermission, SetEgressPermission,
};

fn host(name: &str) -> EgressHost {
    EgressHost {
        host: name.into(),
        port: 443,
    }
}

#[test]
fn only_accepts_exact_provider_destinations() {
    for name in ["api.openai.com", "openrouter.ai"] {
        let mut destination = host(name);
        assert!(policy(&destination).is_ok());
        destination.port = 8443;
        assert!(policy(&destination).is_err());
    }
    for name in [
        "api.openai.com.",
        "api.openai.com.example",
        "*.openrouter.ai",
        "OPENROUTER.AI",
        "127.0.0.1",
        "",
    ] {
        assert!(policy(&host(name)).is_err());
    }
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn egress_authority_cannot_be_created_by_use_or_reinstated_after_revocation() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let destination = host("api.openai.com");
    let other = host("openrouter.ai");
    assert!(verify(&js, &destination, false).await.is_err());
    assert!(js.get_stream(constants::STREAM).await.is_err());
    assert!(verify(&js, &host("unapproved.example"), true).await.is_err());
    assert!(js.get_stream(constants::STREAM).await.is_err());

    let pin = verify(&js, &destination, true).await.unwrap();
    assert_eq!(pin.subject.as_option(), Some(&gateway()));
    assert_eq!(pin.kind.as_known(), Some(PolicyRuleKind::EgressPermission));
    assert!(pin.stream_revision > 0);
    assert_eq!(verify(&js, &destination, false).await.unwrap(), pin);
    assert_eq!(verify(&js, &destination, true).await.unwrap(), pin);
    assert!(verify(&js, &other, false).await.is_err());
    assert!(verify(&js, &other, true).await.is_err());

    let permissions = open(&js, false).await.unwrap();
    let mut wide = policy(&destination).unwrap();
    wide.permitted.extend(policy(&other).unwrap().permitted);
    let change = ChangeEgressHistory::replace(SetEgressPermission {
        subject: gateway().into(),
        policy: wide.into(),
    })
    .unwrap();
    let revision = permissions
        .update(
            &change,
            CommandId::new(uuid::Uuid::new_v4()),
            pin.stream_revision.try_into().unwrap(),
        )
        .await
        .unwrap();
    assert!(verify(&js, &destination, false).await.is_err());
    let clear = ChangeEgressHistory::clear(ClearEgressPermission {
        subject: gateway().into(),
    })
    .unwrap();
    permissions
        .update(&clear, CommandId::new(uuid::Uuid::new_v4()), revision)
        .await
        .unwrap();
    assert!(verify(&js, &destination, false).await.is_err());
    assert!(verify(&js, &destination, true).await.is_err());
}
