//! Deployment-wide worker decisions. Never attach user-supplied headers, raw
//! requests, model names, registration identifiers or account credentials.
use super::*;
use opentelemetry::trace::TraceContextExt as _;
use std::num::NonZeroUsize;
use tokio_util::sync::CancellationToken;
use trogon_audit::{
    Actor, AuditName, AuditStream, AuditWriter, DecisionFacts, DecisionOutcome, Disposition, Enforcement,
    JetStreamSink, Record, RecordScope, Stamper, Surface, WriterConfig, WriterId, WriterIdentity, ensure_audit_stream,
};
use trogon_nats::NatsToken;
use trogon_std::{time::SystemClock, uuid::UuidV7Generator};

#[path = "worker_activity.rs"]
mod activity;

const SOURCE: &str = "AGENT_CONNECTION_PERMISSIONS";

fn rule_id(id: &str) -> String {
    format!("connection-{}", hex::encode(Sha256::digest(id.as_bytes())))
}

pub enum Decision<'a> {
    Deny,
    DenyTarget(&'a str),
    Permit(&'a str, u64),
}

pub struct Audit {
    js: jetstream::Context,
    usage: Option<activity::Usage>,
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
            JetStreamSink::with_defaults(js.clone()),
            identity.clone(),
            WriterConfig::default(),
            &stamper,
        );
        let shutdown = CancellationToken::new();
        writer.spawn_drain(shutdown.clone());
        Ok(Self {
            usage: activity::Usage::open(&js).await,
            js,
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
        decision: Decision<'_>,
    ) -> Result<(), Code> {
        let actor = match caller {
            Some(caller) => Actor::Agent {
                agent_id: AuditName::new(caller.agent()).map_err(|_| constants::DOWN)?,
            },
            None => Actor::Unattributed,
        };
        let mut scope = RecordScope::new(self.identity.tenant().clone(), self.identity.project().clone(), actor);
        let context = opentelemetry::Context::current();
        let span = context.span();
        let trace = span.span_context();
        if trace.is_valid() && trace.is_sampled() {
            scope = scope
                .with_trace_id(trogon_audit::TraceId::new(trace.trace_id().to_string()).map_err(|_| constants::DOWN)?);
        }
        let permit = matches!(decision, Decision::Permit(..));
        let outcome = if permit {
            DecisionOutcome::Allow(Enforcement::Enforce)
        } else {
            DecisionOutcome::Deny
        };
        let mut facts = DecisionFacts::new(
            Surface::Egress,
            AuditName::new(op).map_err(|_| constants::DOWN)?,
            outcome,
        );
        if let Decision::Permit(id, _) | Decision::DenyTarget(id) = decision {
            facts
                .rule_ids
                .push(AuditName::new(rule_id(id)).map_err(|_| constants::DOWN)?);
            facts.policy_source = Some(AuditName::new(SOURCE).map_err(|_| constants::DOWN)?);
        }
        if let Decision::Permit(_, revision) = decision {
            facts.projection_revision = Some(revision);
        }
        let result = self
            .writer
            .write(Record::decision(scope, facts, self.stamper.stamp()))
            .await
            .map_err(|_| constants::DOWN)?;
        if permit && result != Disposition::Stored {
            return Err(constants::DOWN);
        }
        Ok(())
    }
}
