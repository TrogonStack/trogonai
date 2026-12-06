use anyhow::Result;
use async_nats::jetstream;
use board_domain::watcher::Target;
use trogon_audit::{
    Actor, AuditName, AuditWriter, DecisionFacts, DecisionOutcome, Enforcement, JetStreamSink, ReasonCode, Record,
    RecordScope, Stamper, Surface, WriterConfig, WriterId, WriterIdentity,
};
use trogon_nats::NatsToken;
use trogon_std::{time::SystemClock, uuid::UuidV7Generator};

pub(super) struct WatcherAudit {
    writer: AuditWriter<JetStreamSink<jetstream::Context>>,
    stamper: Stamper<SystemClock, UuidV7Generator>,
    scope: RecordScope,
}

impl WatcherAudit {
    pub(super) fn new(js: jetstream::Context, tenant: &str, project: &str) -> Result<Self> {
        let tenant = AuditName::new(tenant)?;
        let project = NatsToken::new(project)?;
        let service = "board-watcher";
        let identity = WriterIdentity::new(
            WriterId::new(service)?,
            NatsToken::new(service)?,
            tenant.clone(),
            project.clone(),
        );
        let stamper = Stamper::new(SystemClock, UuidV7Generator);
        let writer = AuditWriter::new(
            JetStreamSink::with_defaults(js),
            identity,
            WriterConfig::default(),
            &stamper,
        );
        let scope = RecordScope::new(
            tenant,
            project,
            Actor::Service {
                service_id: AuditName::new(service)?,
            },
        );
        Ok(Self { writer, stamper, scope })
    }

    pub(super) async fn decision(&self, target: &Target, permitted: bool) -> Result<()> {
        let target = AuditName::new(match target {
            Target::Nats(_) => "watcher.nats",
            Target::Http(_) => "watcher.http",
        })?;
        let outcome = if permitted {
            DecisionOutcome::Allow(Enforcement::Enforce)
        } else {
            DecisionOutcome::Deny
        };
        let mut facts = DecisionFacts::new(Surface::Egress, target, outcome);
        facts.policy_source = Some(AuditName::new("board.watcher.egress")?);
        if !permitted {
            facts.reason = Some(ReasonCode::new("destination_unavailable_or_unpermitted")?);
        }
        self.writer
            .write(Record::decision(self.scope.clone(), facts, self.stamper.stamp()))
            .await?;
        Ok(())
    }

    pub(super) async fn drain(&self) {
        self.writer.drain_once().await;
    }
}
