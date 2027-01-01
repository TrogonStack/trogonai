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
use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::{
    EgressDestination, EgressHost, EgressPermissionPolicy, InitializeEgressPermission,
};
use trogonai_identity_proto::trogonai::{
    platform::workload_identity::v1alpha1::WorkloadRole,
    policy::subjects::v1alpha1::{PolicyRuleKind, PolicyRuleRef, PolicySubject, policy_subject},
};

mod constants;

async fn open(js: &jetstream::Context, create: bool) -> Result<JetStreamEgressPermissions, ()> {
    let (events, snapshots) = if create {
        let events = ensure_stream(
            js,
            jetstream::stream::Config {
                name: constants::STREAM.into(),
                subjects: vec![format!("{}.>", constants::PREFIX)],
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
                bucket: constants::SNAPSHOTS.into(),
                history: 1,
                ..Default::default()
            },
        )
        .await
        .map_err(|_| ())?;
        (events, snapshots)
    } else {
        let events = js.get_stream(constants::STREAM).await.map_err(|_| ())?;
        let snapshots = js.get_key_value(constants::SNAPSHOTS).await.map_err(|_| ())?;
        (events, snapshots)
    };
    JetStreamEgressPermissions::new(js.clone(), events, snapshots, constants::PREFIX).map_err(|_| ())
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
mod tests;
