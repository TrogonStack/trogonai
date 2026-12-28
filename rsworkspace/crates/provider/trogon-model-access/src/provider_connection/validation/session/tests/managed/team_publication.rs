//! Exercise publication with a verified plan and separate runtime fixtures.

use async_nats::jetstream::kv;
use serde_json::Value;
use trogon_team_nats::{TeamSessionPublisher, TrustedTeamSessionRuntime};

use super::{ManagedSession, Routes, SessionRouteError};

pub(super) fn fixture_runtime() -> TrustedTeamSessionRuntime {
    TrustedTeamSessionRuntime {
        tenant_id: "demo".into(),
        team_id: "checkout".into(),
        installation_id: "installation-fixture".into(),
        native_session_id: "native-session-fixture".into(),
        caller_id: "broker-caller".into(),
        collaboration_ref: "checkout".into(),
    }
}

pub(super) fn binding_key(runtime: &TrustedTeamSessionRuntime) -> String {
    format!(
        "{}.{}",
        hex::encode(&runtime.tenant_id),
        hex::encode(&runtime.caller_id)
    )
}

impl ManagedSession {
    pub(in super::super) async fn check_team_publication(&self, routes: &Routes) {
        let js = &self.js;
        let sessions = js
            .create_key_value(kv::Config {
                bucket: "TEAM_SESSIONS".into(),
                history: 5,
                ..Default::default()
            })
            .await
            .unwrap();
        let runtime = fixture_runtime();
        assert!(sessions.entry(binding_key(&runtime)).await.unwrap().is_none());
        let publisher = TeamSessionPublisher::open(js).await.unwrap();

        let verified = self.verify(routes).await.unwrap();
        let identity = verified.identity();
        let revision = publisher.publish(identity, &runtime).await.unwrap();
        assert!(revision > 0);
        let retry = self.verify(routes).await.unwrap();
        assert_eq!(publisher.publish(retry.identity(), &runtime).await.unwrap(), revision);

        let entry = sessions.entry(binding_key(&runtime)).await.unwrap().expect("binding");
        assert_eq!(entry.revision, revision);
        let record: Value = serde_json::from_slice(&entry.value).unwrap();
        assert_eq!(record["session_id"], self.history.key.session_id());
        assert_eq!(record["project_id"], identity.project_id().value);
        assert_eq!(record["agent_id"], identity.agent_revision().agent_id);
        assert_eq!(record["agent_revision"], identity.agent_revision().revision_number);
        assert_eq!(record["tenant_id"], runtime.tenant_id);
        assert_eq!(record["team_id"], runtime.team_id);
        assert_eq!(record["caller_id"], runtime.caller_id);
        assert_eq!(record["installation_id"], runtime.installation_id);
        assert_eq!(record["native_session_id"], runtime.native_session_id);
        assert_eq!(record["collaboration_ref"], runtime.collaboration_ref);

        let mut mismatched = runtime.clone();
        mismatched.installation_id = "installation-other".into();
        assert!(publisher.publish(identity, &mismatched).await.is_err());

        self.launch_owner.send_replace(false);
        assert!(matches!(self.verify(routes).await, Err(SessionRouteError::Attestation)));

        // Losing launch authority blocks fresh verification. The owner still
        // needs the original revision to tear down its existing binding.
        assert!(publisher.revoke(identity, &runtime, revision + 1).await.is_err());
        assert_eq!(
            sessions.entry(binding_key(&runtime)).await.unwrap().unwrap().revision,
            revision
        );
        publisher.revoke(identity, &runtime, revision).await.unwrap();
        assert!(
            sessions
                .entry(binding_key(&runtime))
                .await
                .unwrap()
                .is_none_or(|entry| entry.operation != kv::Operation::Put)
        );

        self.launch_owner.send_replace(true);
        let restored = self.verify(routes).await.unwrap();
        assert!(publisher.publish(restored.identity(), &runtime).await.is_err());
    }
}
