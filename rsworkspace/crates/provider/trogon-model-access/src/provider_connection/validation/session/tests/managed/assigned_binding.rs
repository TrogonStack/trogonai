//! The runtime supplies the mapping independently of the verified Ready plan.
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_nats::jetstream::kv;
use trogon_team_nats::{ReadyAttemptPin, TeamSessionAssignmentPublisher, VerifiedBrokerAccount};

use super::super::super::TeamBindingError;
use super::{ManagedSession, Routes, grants, team_membership, team_publication::fixture_runtime};

#[derive(Clone, Copy)]
pub(in super::super) enum EndBinding {
    Launch,
    Approval,
    Assignment,
    Expiry,
    Stop,
}

impl ManagedSession {
    pub(in super::super) async fn check_assigned_binding(&self, routes: &Arc<Routes>, model: &str, end: EndBinding) {
        let js = &self.js;
        let bucket = |name: &str| kv::Config {
            bucket: name.into(),
            history: 5,
            ..Default::default()
        };
        let sessions = js.create_key_value(bucket("TEAM_SESSIONS")).await.unwrap();
        js.create_key_value(bucket("TEAM_SESSION_ASSIGNMENTS")).await.unwrap();
        let verified = self.verify(routes).await.unwrap();
        let plan = verified.identity();
        let launch = verified.launch();
        let broker = VerifiedBrokerAccount::from_verified(launch.tenant.as_str()).unwrap();
        let pin = ReadyAttemptPin::new(&launch.attempt, launch.start_digest).unwrap();
        let runtime = fixture_runtime();
        let key = format!(
            "{}.{}",
            hex::encode(&runtime.tenant_id),
            hex::encode(&runtime.caller_id)
        );
        let assignments = TeamSessionAssignmentPublisher::open(js).await.unwrap();
        let access = team_membership::team_access(js, plan)
            .await
            .with_required_session_assignments();
        let (approval, policy) = grants::approve(self, routes, model);
        let bind = || routes.bind_team_session(self.history.runtime.clone(), &policy, js);

        assert!(matches!(bind().await, Err(TeamBindingError::Assignment)));
        assert!(sessions.entry(&key).await.unwrap().is_none());
        let lifetime = if matches!(end, EndBinding::Expiry) { 8 } else { 600 };
        let expiry = u64::try_from(
            (SystemTime::now() + Duration::from_secs(lifetime))
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_millis(),
        )
        .unwrap();
        let revision = assignments.create(plan, &broker, &pin, &runtime, expiry).await.unwrap();
        self.launch_owner.send_replace(false);
        assert!(matches!(bind().await, Err(TeamBindingError::Ready(_))));
        assert!(sessions.entry(&key).await.unwrap().is_none());
        self.launch_owner.send_replace(true);
        let binding = bind().await.unwrap();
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
        assert!(access.resolve(&resolved.agent_id).await.is_err());

        let revoke = || assignments.revoke(plan, &broker, &pin, &runtime, revision);
        match end {
            EndBinding::Launch => {
                self.launch_owner.send_replace(false);
            }
            EndBinding::Approval => {
                approval.send_replace(false);
            }
            EndBinding::Assignment => {
                revoke().await.unwrap();
                // The Team host must deny access before the owner's next periodic check.
                assert!(access.resolve(&runtime.caller_id).await.is_err());
            }
            EndBinding::Expiry => {}
            EndBinding::Stop => {
                let other = team_membership::mismatched_registry(js, plan).await;
                assert_eq!(
                    other.resolve(&runtime.caller_id).await,
                    Err(trogon_team_service::TeamServiceError::Denied)
                );
                assert_eq!(access.resolve(&runtime.caller_id).await.unwrap(), resolved);
            }
        }
        if matches!(end, EndBinding::Stop) {
            binding.stop().await.unwrap();
        } else {
            let closed = tokio::time::timeout(Duration::from_secs(20), binding.wait())
                .await
                .unwrap();
            assert!(matches!(closed, Err(TeamBindingError::Assignment)));
        }
        assert!(
            sessions
                .entry(&key)
                .await
                .unwrap()
                .is_none_or(|row| row.operation != kv::Operation::Put)
        );
        assert!(access.resolve(&runtime.caller_id).await.is_err());
        self.launch_owner.send_replace(true);
        approval.send_replace(true);
        assert!(matches!(bind().await, Err(TeamBindingError::Assignment)));
        if !matches!(end, EndBinding::Assignment) {
            revoke().await.unwrap();
        }
    }
}
