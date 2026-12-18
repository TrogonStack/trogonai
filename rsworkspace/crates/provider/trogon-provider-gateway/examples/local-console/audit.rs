//! Deployment-wide worker decisions. Never attach user-supplied headers, raw
//! requests, model names, registration identifiers or account credentials.
use super::*;
use std::num::NonZeroUsize;
use tokio_util::sync::CancellationToken;
use trogon_audit::{
    Actor, AuditName, AuditStream, AuditWriter, DecisionFacts, DecisionOutcome, Disposition, Enforcement,
    JetStreamSink, Record, RecordScope, Stamper, Surface, WriterConfig, WriterId, WriterIdentity, ensure_audit_stream,
};
use trogon_nats::NatsToken;
use trogon_std::{time::SystemClock, uuid::UuidV7Generator};

pub struct Audit {
    identity: WriterIdentity,
    writer: AuditWriter<JetStreamSink<jetstream::Context>>,
    stamper: Stamper<SystemClock, UuidV7Generator>,
    shutdown: CancellationToken,
}

impl Drop for Audit {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

impl Audit {
    pub async fn open(js: jetstream::Context, tenant: &TenantAccount) -> Result<Self, ()> {
        ensure_audit_stream(&js, AuditStream::Audit, NonZeroUsize::MIN)
            .await
            .map_err(|_| ())?;
        let identity = WriterIdentity::new(
            WriterId::new("provider-demo").map_err(|_| ())?,
            NatsToken::new("llm_gateway").map_err(|_| ())?,
            AuditName::new(tenant.as_str()).map_err(|_| ())?,
            NatsToken::new("project").map_err(|_| ())?,
        );
        let stamper = Stamper::new(SystemClock, UuidV7Generator);
        let writer = AuditWriter::new(
            JetStreamSink::with_defaults(js),
            identity.clone(),
            WriterConfig::default(),
            &stamper,
        );
        let shutdown = CancellationToken::new();
        writer.spawn_drain(shutdown.clone());
        Ok(Self {
            identity,
            writer,
            stamper,
            shutdown,
        })
    }

    pub async fn decision(
        &self,
        caller: Option<&identity::Caller>,
        op: &'static str,
        permit: Option<(&str, u64)>,
    ) -> Result<(), Code> {
        let actor = match caller {
            Some(caller) => Actor::Agent {
                agent_id: AuditName::new(caller.agent()).map_err(|_| constants::DOWN)?,
            },
            None => Actor::Unattributed,
        };
        let scope = RecordScope::new(self.identity.tenant().clone(), self.identity.project().clone(), actor);
        let outcome = if permit.is_some() {
            DecisionOutcome::Allow(Enforcement::Enforce)
        } else {
            DecisionOutcome::Deny
        };
        let mut facts = DecisionFacts::new(
            Surface::Egress,
            AuditName::new(op).map_err(|_| constants::DOWN)?,
            outcome,
        );
        if let Some((id, revision)) = permit {
            let reference = hex::encode(&Sha256::digest(id.as_bytes())[..8]);
            facts
                .rule_ids
                .push(AuditName::new(format!("connection-{reference}")).map_err(|_| constants::DOWN)?);
            facts.projection_revision = Some(revision);
            facts.policy_source = Some(AuditName::new("AGENT_CONNECTION_PERMISSIONS").map_err(|_| constants::DOWN)?);
        }
        let result = self
            .writer
            .write(Record::decision(scope, facts, self.stamper.stamp()))
            .await
            .map_err(|_| constants::DOWN)?;
        if permit.is_some() && result != Disposition::Stored {
            return Err(constants::DOWN);
        }
        Ok(())
    }
}
