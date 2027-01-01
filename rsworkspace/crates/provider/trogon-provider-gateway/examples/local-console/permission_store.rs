//! Per-agent permission history, shared across slots.
use super::*;
use trogon_connector_control::connection_permissions::{ConnectionPermissionRead, ConnectionPermissionReader};
use trogon_decider_nats::{ensure_bucket, ensure_stream};
use trogonai_identity_proto::trogonai::{
    agents::agents::v1alpha1::AgentId,
    policy::subjects::v1alpha1::{PolicySubject, policy_subject},
};

pub struct Permissions {
    pub(super) js: jetstream::Context,
    pub(super) events: jetstream::stream::Stream,
    pub(super) snapshots: jetstream::kv::Store,
    pub(super) reader: ConnectionPermissionReader,
}

pub(super) fn subject(agent: &str) -> PolicySubject {
    PolicySubject {
        subject: Some(policy_subject::Subject::AgentId(Box::new(AgentId {
            value: agent.into(),
        }))),
    }
}

impl Permissions {
    pub async fn open(js: jetstream::Context) -> Result<Self, ()> {
        let subjects = vec![format!("{}.>", constants::PREFIX)];
        let events = ensure_stream(
            &js,
            jetstream::stream::Config {
                name: "AGENT_CONNECTION_PERMISSIONS".into(),
                subjects: subjects.clone(),
                allow_atomic_publish: true,
                deny_delete: true,
                deny_purge: true,
                ..Default::default()
            },
        )
        .await
        .map_err(|_| ())?;
        let actual = &events.cached_info().config;
        if actual.subjects != subjects
            || actual.mirror.is_some()
            || actual.sources.as_ref().is_some_and(|s| !s.is_empty())
            || actual.republish.is_some()
        {
            return Err(());
        }
        let snapshots = ensure_bucket(
            &js,
            jetstream::kv::Config {
                bucket: "AGENT_PERMISSION_SNAPSHOTS".into(),
                history: 1,
                ..Default::default()
            },
        )
        .await
        .map_err(|_| ())?;
        let reader = ConnectionPermissionReader::new(js.clone(), events.clone(), snapshots.clone(), constants::PREFIX)
            .map_err(|_| ())?;
        Ok(Self {
            js,
            events,
            snapshots,
            reader,
        })
    }

    pub async fn load(&self, name: &str) -> Result<ConnectionPermissionRead, Code> {
        self.reader.load(&subject(name)).await.map_err(|_| constants::DOWN)
    }
}
