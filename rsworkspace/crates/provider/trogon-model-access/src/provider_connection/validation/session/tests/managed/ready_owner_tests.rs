//! Exclusive Ready ownership: assignment issuance and binding as one owner.

use std::future;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_nats::jetstream::kv;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use trogon_team_nats::TeamSessionPublisher;
use trogon_team_service::TeamServiceError;

use super::super::super::TeamBindingError;
use super::{
    ManagedSession, Routes, grants, team_membership,
    team_publication::{binding_key, fixture_runtime},
};

#[derive(Clone, Copy)]
pub(in super::super) enum ReadyOwner {
    ExclusiveStop,
    Approval,
    Collision,
    Denied,
    SupervisedWorkerError,
    SupervisedApproval,
    SupervisedCancel,
}

pub(super) fn bucket(name: &str) -> kv::Config {
    kv::Config {
        bucket: name.into(),
        history: 5,
        ..Default::default()
    }
}

pub(super) fn assignment_key(broker: &str, namespace: &str, session: &str, attempt: &str) -> String {
    format!(
        "{}.{}.{}.{}",
        hex::encode(broker),
        hex::encode(namespace),
        hex::encode(session),
        hex::encode(attempt)
    )
}

pub(super) fn tombstoned(entry: Option<kv::Entry>) -> bool {
    entry.is_some_and(|row| row.operation == kv::Operation::Delete)
}

impl ManagedSession {
    pub(in super::super) async fn check_ready_owner(&self, routes: &Arc<Routes>, model: &str, case: ReadyOwner) {
        let js = &self.js;
        let sessions = js.create_key_value(bucket("TEAM_SESSIONS")).await.unwrap();
        let assignments = js.create_key_value(bucket("TEAM_SESSION_ASSIGNMENTS")).await.unwrap();
        let verified = self.verify(routes).await.unwrap();
        let plan = verified.identity();
        let launch = verified.launch();
        let runtime = fixture_runtime();
        let session_key = binding_key(&runtime);
        let inventory_key = assignment_key(
            launch.tenant.as_str(),
            self.history.key.namespace().as_str(),
            self.history.key.session_id(),
            &launch.attempt,
        );
        let access = team_membership::team_access(js, plan)
            .await
            .with_required_session_assignments();
        let (approval, policy) = grants::approve(self, routes, model);
        let expiry = u64::MAX;
        let own = || routes.own_team_session(self.history.runtime.clone(), &policy, js, runtime.clone(), expiry);

        match case {
            ReadyOwner::Denied => {
                approval.send_replace(false);
                assert!(matches!(own().await, Err(TeamBindingError::Assignment)));
                assert!(sessions.entry(&session_key).await.unwrap().is_none());
                assert!(assignments.entry(&inventory_key).await.unwrap().is_none());
                return;
            }
            ReadyOwner::Collision => {
                let publisher = TeamSessionPublisher::open(js).await.unwrap();
                let prior = publisher.publish(plan, &runtime).await.unwrap();
                let before = sessions.entry(&session_key).await.unwrap().expect("v1 binding");
                assert_eq!(before.revision, prior);
                assert!(matches!(own().await, Err(TeamBindingError::Assignment)));
                assert!(tombstoned(assignments.entry(&inventory_key).await.unwrap()));
                let after = sessions.entry(&session_key).await.unwrap().expect("v1 binding");
                assert_eq!(after.revision, prior);
                assert_eq!(after.value, before.value);
                publisher.revoke(plan, &runtime, prior).await.unwrap();
                let mut fresh = runtime.clone();
                fresh.caller_id = "fresh-caller".into();
                assert!(matches!(
                    routes
                        .own_team_session(self.history.runtime.clone(), &policy, js, fresh, expiry)
                        .await,
                    Err(TeamBindingError::Assignment)
                ));
                return;
            }
            ReadyOwner::ExclusiveStop
            | ReadyOwner::Approval
            | ReadyOwner::SupervisedWorkerError
            | ReadyOwner::SupervisedApproval
            | ReadyOwner::SupervisedCancel => {}
        }

        let binding = own().await.unwrap();
        let resolved = access.resolve(&runtime.caller_id).await.unwrap();
        assert_eq!(resolved.agent_id, plan.agent_revision().agent_id);
        assert_eq!(resolved.agent_revision, plan.agent_revision().revision_number);
        assert_eq!(resolved.project_id, plan.project_id().value);
        assert_eq!(resolved.session_id, self.history.key.session_id());
        assert_eq!(resolved.native_session_id, runtime.native_session_id);
        assert_eq!(resolved.installation_id, runtime.installation_id);
        assert_eq!(resolved.team_id, runtime.team_id);
        assert_eq!(resolved.tenant_id, runtime.tenant_id);
        assert_eq!(resolved.collaboration_ref, runtime.collaboration_ref);
        assert!(
            sessions
                .entry(&session_key)
                .await
                .unwrap()
                .is_some_and(|row| row.operation == kv::Operation::Put)
        );
        let issued = assignments
            .entry(&inventory_key)
            .await
            .unwrap()
            .expect("live assignment");
        let record: serde_json::Value = serde_json::from_slice(&issued.value).unwrap();
        let latest = (SystemTime::now() + super::super::AUTHORITY_LIFETIME)
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis();
        assert!(u128::from(record["expires_at_ms"].as_u64().unwrap()) <= latest);
        assert!(matches!(own().await, Err(TeamBindingError::Assignment)));
        assert!(matches!(
            routes
                .bind_team_session(self.history.runtime.clone(), &policy, js)
                .await,
            Err(TeamBindingError::Assignment)
        ));
        assert_eq!(access.resolve(&runtime.caller_id).await.unwrap(), resolved);

        match case {
            ReadyOwner::ExclusiveStop => {
                binding.stop().await.unwrap();
            }
            ReadyOwner::Approval => {
                approval.send_replace(false);
                let closed = tokio::time::timeout(Duration::from_secs(20), binding.wait())
                    .await
                    .unwrap();
                assert!(matches!(closed, Err(TeamBindingError::Assignment)));
            }
            ReadyOwner::SupervisedWorkerError => {
                let outcome = binding.supervise(async { Err::<(), _>("worker failed") }).await;
                assert_eq!(outcome.unwrap(), Err("worker failed"));
            }
            ReadyOwner::SupervisedApproval => {
                let dropped = CancellationToken::new();
                let worker = async {
                    let _guard = dropped.clone().drop_guard();
                    approval.send_replace(false);
                    future::pending::<()>().await
                };
                let closed = tokio::time::timeout(Duration::from_secs(20), binding.supervise(worker))
                    .await
                    .unwrap();
                assert!(matches!(closed, Err(TeamBindingError::Assignment)));
                assert!(dropped.is_cancelled());
            }
            ReadyOwner::SupervisedCancel => {
                let (entered, started) = oneshot::channel();
                let supervised = tokio::spawn(binding.supervise(async move {
                    entered.send(()).unwrap();
                    future::pending::<()>().await
                }));
                tokio::time::timeout(Duration::from_secs(20), started)
                    .await
                    .unwrap()
                    .unwrap();
                supervised.abort();
                assert!(supervised.await.unwrap_err().is_cancelled());
                tokio::time::timeout(Duration::from_secs(20), async {
                    loop {
                        if tombstoned(sessions.entry(&session_key).await.unwrap())
                            && tombstoned(assignments.entry(&inventory_key).await.unwrap())
                        {
                            break;
                        }
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .expect("detached cleanup must tombstone binding and assignment");
            }
            ReadyOwner::Collision | ReadyOwner::Denied => unreachable!("handled above"),
        }

        assert!(tombstoned(sessions.entry(&session_key).await.unwrap()));
        assert!(tombstoned(assignments.entry(&inventory_key).await.unwrap()));
        assert_eq!(access.resolve(&runtime.caller_id).await, Err(TeamServiceError::Denied));
        self.launch_owner.send_replace(true);
        approval.send_replace(true);
        assert!(matches!(own().await, Err(TeamBindingError::Assignment)));
        assert!(tombstoned(sessions.entry(&session_key).await.unwrap()));
        assert!(tombstoned(assignments.entry(&inventory_key).await.unwrap()));
    }
}

#[tokio::test]
async fn ready_owner_exclusive_create_bind_and_stop_retires_both() {
    Box::pin(super::super::run_managed_session(
        None,
        super::super::Endpoint::OpenAi,
        super::super::Check::ReadyOwner(ReadyOwner::ExclusiveStop),
    ))
    .await;
}

#[tokio::test]
async fn ready_owner_primary_withdrawal_retires_both_without_reuse() {
    Box::pin(super::super::run_managed_session(
        None,
        super::super::Endpoint::OpenAi,
        super::super::Check::ReadyOwner(ReadyOwner::Approval),
    ))
    .await;
}

#[tokio::test]
async fn ready_owner_v1_collision_rolls_back_assignment_only() {
    Box::pin(super::super::run_managed_session(
        None,
        super::super::Endpoint::OpenAi,
        super::super::Check::ReadyOwner(ReadyOwner::Collision),
    ))
    .await;
}

#[tokio::test]
async fn ready_owner_refuses_without_live_approval() {
    Box::pin(super::super::run_managed_session(
        None,
        super::super::Endpoint::OpenAi,
        super::super::Check::ReadyOwner(ReadyOwner::Denied),
    ))
    .await;
}

#[tokio::test]
async fn ready_owner_supervised_worker_error_survives_cleanup() {
    Box::pin(super::super::run_managed_session(
        None,
        super::super::Endpoint::OpenAi,
        super::super::Check::ReadyOwner(ReadyOwner::SupervisedWorkerError),
    ))
    .await;
}

#[tokio::test]
async fn ready_owner_supervised_approval_withdrawal_drops_worker() {
    Box::pin(super::super::run_managed_session(
        None,
        super::super::Endpoint::OpenAi,
        super::super::Check::ReadyOwner(ReadyOwner::SupervisedApproval),
    ))
    .await;
}

#[tokio::test]
async fn ready_owner_supervised_task_cancel_retires_both() {
    Box::pin(super::super::run_managed_session(
        None,
        super::super::Endpoint::OpenAi,
        super::super::Check::ReadyOwner(ReadyOwner::SupervisedCancel),
    ))
    .await;
}
