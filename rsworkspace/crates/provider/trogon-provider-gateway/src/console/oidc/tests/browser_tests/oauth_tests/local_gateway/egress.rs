//! One policy history for the LLM Gateway role in this connection's NATS account.
//! Only initial enrollment may create it. Later requests must see a live permit.
use std::time::SystemTime;

use async_nats::jetstream;
use buffa::{Message as _, MessageName as _};
use trogon_connector_control::egress_permissions::JetStreamEgressPermissions;
use trogon_decider_nats::{ensure_bucket, ensure_stream};
use trogon_decider_runtime::CommandId;
use trogon_policy_eval::{
    Action, Chain, Effective, EgressHostName, EgressPermission, EnforcementMode, Evaluator, InMemoryPolicyView, Phase,
    PolicySnapshot, Port, Request, StalenessBudget, Subject, egress_history::InitializeEgressHistory,
};
use trogonai_proto::{
    platform::workload_identity::v1alpha1::WorkloadRole,
    policy::{
        egress_permissions::v1alpha1::{
            EgressDestination, EgressHost, EgressPermissionPolicy, InitializeEgressPermission,
        },
        subjects::v1alpha1::{PolicyRuleKind, PolicyRuleRef, PolicySubject, policy_subject},
    },
};

const STREAM: &str = "MODEL_EGRESS";
const PREFIX: &str = "policy.egress";
const SNAPSHOTS: &str = "MODEL_EGRESS_SNAPSHOTS";

async fn open(js: &jetstream::Context, create: bool) -> Result<JetStreamEgressPermissions, ()> {
    let (events, snapshots) = if create {
        let events = ensure_stream(
            js,
            jetstream::stream::Config {
                name: STREAM.into(),
                subjects: vec![format!("{PREFIX}.>")],
                allow_atomic_publish: true,
                deny_delete: true,
                deny_purge: true,
                ..Default::default()
            },
        )
        .await
        .map_err(|_| ())?;
        let snapshots = ensure_bucket(
            js,
            jetstream::kv::Config {
                bucket: SNAPSHOTS.into(),
                history: 1,
                ..Default::default()
            },
        )
        .await
        .map_err(|_| ())?;
        (events, snapshots)
    } else {
        let events = js.get_stream(STREAM).await.map_err(|_| ())?;
        let snapshots = js.get_key_value(SNAPSHOTS).await.map_err(|_| ())?;
        (events, snapshots)
    };
    JetStreamEgressPermissions::new(js.clone(), events, snapshots, PREFIX).map_err(|_| ())
}

fn gateway() -> PolicySubject {
    PolicySubject {
        subject: Some(policy_subject::Subject::Workload(WorkloadRole::LlmGateway.into())),
    }
}

fn policy(destination: &EgressHost) -> Result<EgressPermissionPolicy, ()> {
    if destination.port != 443 || !matches!(destination.host.as_str(), "api.openai.com" | "openrouter.ai") {
        return Err(());
    }
    Ok(EgressPermissionPolicy {
        permitted: vec![EgressDestination {
            destination: destination.clone().into(),
        }],
    })
}

pub(super) async fn verify(
    js: &jetstream::Context,
    destination: &EgressHost,
    create: bool,
) -> Result<PolicyRuleRef, ()> {
    let expected = policy(destination)?;
    let permissions = open(js, create).await?;
    let subject = gateway();
    let as_of = SystemTime::now();
    let mut current = permissions.load(&subject).await.map_err(|_| ())?;
    if create && current.revision.is_none() {
        let command = InitializeEgressPermission {
            subject: subject.clone().into(),
            policy: expected.clone().into(),
            provisioning_id: None,
        };
        let mut key = InitializeEgressPermission::FULL_NAME.as_bytes().to_vec();
        key.extend(command.encode_to_vec());
        let id = CommandId::derive(&uuid::Uuid::NAMESPACE_URL, &key);
        let genesis = InitializeEgressHistory::new(command).map_err(|_| ())?;
        permissions.initialize(&genesis, id).await.map_err(|_| ())?;
        current = permissions.load(&subject).await.map_err(|_| ())?;
    }
    let revision = current.revision.ok_or(())?.as_u64();
    let actual = current.state.policy().ok_or(())?;
    if actual != &expected {
        return Err(());
    }
    let role = Subject::try_from(&subject).map_err(|_| ())?;
    let snapshot = PolicySnapshot::builder(as_of)
        .egress_permission(
            role.clone(),
            revision,
            EgressPermission::try_from(actual).map_err(|_| ())?,
        )
        .build();
    let request = Request::without_delegation(
        Chain::starting_with(role, []),
        Action::EgressConnect {
            host: EgressHostName::new(destination.host.as_str()).map_err(|_| ())?,
            port: Port::try_from(destination.port).map_err(|_| ())?,
        },
        Phase::ProtectedAction,
    );
    let evaluator = Evaluator::new(EnforcementMode::Enforce, StalenessBudget::default());
    let decision = evaluator.evaluate(&InMemoryPolicyView::new(snapshot), &request, &[], SystemTime::now());
    if !matches!(decision.effective(), Effective::Admit) {
        return Err(());
    }
    Ok(PolicyRuleRef {
        kind: PolicyRuleKind::EgressPermission.into(),
        subject: subject.into(),
        stream_revision: revision,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use trogon_nats::test_support::JetStreamTestServer;
    use trogon_policy_eval::egress_history::ChangeEgressHistory;
    use trogonai_proto::policy::egress_permissions::v1alpha1::{ClearEgressPermission, SetEgressPermission};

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
        assert!(js.get_stream(STREAM).await.is_err());
        assert!(verify(&js, &host("unapproved.example"), true).await.is_err());
        assert!(js.get_stream(STREAM).await.is_err());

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
}
