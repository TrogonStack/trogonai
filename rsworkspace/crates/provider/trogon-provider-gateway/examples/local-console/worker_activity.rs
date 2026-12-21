//! The audit decision identifies the worker and connection. An optional,
//! short-lived completion is joined by the gateway's full, server-minted trace ID.
use super::*;
use buffa::Message as _;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use trogon_provider_gateway::llm::telemetry::{WorkerCompletion, WorkerObserver};
use trogonai_proto::platform::audit::v1::{
    AuditDecision, AuditRecord, EnforcementMode, GatewaySurface, audit_actor::Kind, audit_record::Detail,
};

pub(super) struct Usage {
    observer: WorkerObserver,
    store: jetstream::kv::Store,
}

#[derive(serde::Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Summary {
    outcome: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_tokens: Option<u64>,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct Activity<'a> {
    agent: &'a str,
    operation: &'a str,
    decision: &'static str,
    occurred_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    trace: Option<&'a str>,
    #[serde(flatten)]
    completion: Option<Summary>,
}

impl Usage {
    pub(super) async fn open(js: &jetstream::Context) -> Option<Self> {
        let store = trogon_decider_nats::ensure_bucket(
            js,
            jetstream::kv::Config {
                bucket: "WORKER_COMPLETIONS".into(),
                history: 1,
                max_age: Duration::from_secs(86400),
                max_bytes: 4 * 1024 * 1024,
                ..Default::default()
            },
        )
        .await
        .ok()?;
        let writer = store.clone();
        let (sender, mut updates) = tokio::sync::mpsc::channel::<WorkerCompletion>(64);
        tokio::spawn(async move {
            while let Some(update) = updates.recv().await {
                let count = |n: i64| u64::try_from(n).ok().filter(|n| *n < 1 << 53);
                let summary = Summary {
                    outcome: update.outcome.into(),
                    input_tokens: update.input_tokens.and_then(count),
                    output_tokens: update.output_tokens.and_then(count),
                };
                if let Ok(data) = serde_json::to_vec(&summary) {
                    let _ = writer.create(update.trace.to_string(), data.into()).await;
                }
            }
        });
        Some(Self {
            observer: WorkerObserver(sender),
            store,
        })
    }

    async fn lookup(&self, trace: &str) -> Option<Summary> {
        let data = self.store.get(trace).await.ok()??;
        serde_json::from_slice(&data).ok()
    }
}

impl Audit {
    pub fn observe(&self, response: &mut Response) {
        if let Some(usage) = &self.usage {
            response.extensions_mut().insert(usage.observer.clone());
        }
    }

    pub async fn recent(&self, id: &str) -> Option<Vec<Value>> {
        // A slow or missing history must not prevent the owner from revoking access.
        tokio::time::timeout(Duration::from_secs(2), self.read_activity(id))
            .await
            .ok()?
    }

    async fn read_activity(&self, id: &str) -> Option<Vec<Value>> {
        let stream = self.js.get_stream("AUDIT").await.ok()?;
        let state = &stream.cached_info().state;
        let target = rule_id(id);
        let mut rows = Vec::new();
        for sequence in (state.first_sequence.max(1)..=state.last_sequence)
            .rev()
            .take(constants::WINDOW)
        {
            let message = stream.get_raw_message(sequence).await.ok()?;
            let record = AuditRecord::decode_from_slice(&message.payload).ok()?;
            let Some(mut row) = project(&record, self.identity.tenant().as_str(), &target) else {
                continue;
            };
            if row.decision == "allow"
                && let Some(usage) = &self.usage
                && let Some(trace) = record.trace_id.as_deref().filter(|_| row.trace.is_some())
            {
                row.completion = usage.lookup(trace).await;
            }
            rows.push(serde_json::to_value(row).ok()?);
            if rows.len() == constants::LIMIT {
                break;
            }
        }
        Some(rows)
    }
}

fn project<'a>(record: &'a AuditRecord, tenant: &str, target: &str) -> Option<Activity<'a>> {
    let Detail::GatewayDecision(gateway) = record.detail.as_ref()? else {
        return None;
    };
    let Kind::Agent(agent) = record.actor.kind.as_ref()? else {
        return None;
    };
    let actor = agent.agent_id.value.as_str();
    let facts = record.attribution.as_option()?;
    if record.tenant.value != tenant
        || record.project.value != "project"
        || !constants::AGENTS.contains(&actor)
        || gateway.surface.as_known() != Some(GatewaySurface::GATEWAY_SURFACE_EGRESS)
        || !matches!(gateway.target.as_str(), "models" | "responses")
        || facts.enforcement_mode.as_known() != Some(EnforcementMode::ENFORCEMENT_MODE_ENFORCE)
        || facts.would_deny
        || facts.policy_source.as_deref() != Some(constants::SOURCE)
        || facts.rule_ids.as_slice() != [target]
    {
        return None;
    }
    let decision = match facts.decision.as_known()? {
        AuditDecision::AUDIT_DECISION_ALLOW if facts.projection_revision.is_some_and(|n| n > 0) => "allow",
        AuditDecision::AUDIT_DECISION_DENY => "deny",
        _ => return None,
    };
    let stamp = record.occurred_at.as_option()?;
    let occurred = OffsetDateTime::from_unix_timestamp(stamp.seconds)
        .ok()?
        .replace_nanosecond(stamp.nanos.try_into().ok()?)
        .ok()?
        .format(&Rfc3339)
        .ok()?;
    let trace = record
        .trace_id
        .as_deref()
        .filter(|value| trogon_audit::TraceId::new(value).is_ok())
        .map(|value| &value[..16]);
    Some(Activity {
        agent: actor,
        operation: &gateway.target,
        decision,
        occurred_at: occurred,
        trace,
        completion: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn decision(outcome: DecisionOutcome, operation: &str, agent: &str) -> AuditRecord {
        let scope = RecordScope::new(
            AuditName::new("tenant").unwrap(),
            NatsToken::new("project").unwrap(),
            Actor::Agent {
                agent_id: AuditName::new(agent).unwrap(),
            },
        );
        let mut facts = DecisionFacts::new(Surface::Egress, AuditName::new(operation).unwrap(), outcome);
        facts.rule_ids.push(AuditName::new(rule_id("first")).unwrap());
        facts.policy_source = Some(AuditName::new(constants::SOURCE).unwrap());
        facts.projection_revision = Some(15);
        let stamp = Stamper::new(SystemClock, UuidV7Generator).stamp();
        Record::decision(scope, facts, stamp).message().clone()
    }

    #[test]
    fn activity_requires_enforced_account_scoped_decisions_from_registered_workers() {
        let target = rule_id("first");
        let visible = |record: &AuditRecord| project(record, "tenant", &target).is_some();
        let allow = DecisionOutcome::Allow(Enforcement::Enforce);
        let mut record = decision(allow, "responses", "worker-a");
        assert!(visible(&record));
        assert!(project(&record, "tenant", &rule_id("other")).is_none());
        assert!(project(&record, "another", &target).is_none());
        assert!(!visible(&decision(DecisionOutcome::WouldDeny, "models", "worker-a")));
        assert!(!visible(&decision(allow, "other", "worker-a")));
        assert!(!visible(&decision(allow, "models", "unknown")));
        record.attribution.as_option_mut().unwrap().projection_revision = None;
        assert!(!visible(&record));
        let mut deny = decision(DecisionOutcome::Deny, "models", "worker-b");
        deny.attribution.as_option_mut().unwrap().projection_revision = None;
        assert!(visible(&deny));
        deny.attribution.as_option_mut().unwrap().rule_ids.clear();
        assert!(!visible(&deny));
    }

    #[test]
    #[cfg_attr(
        dylint_lib = "trogon_dylint_lints",
        allow(
            serde_json_macro,
            reason = "test compares a deliberately dynamic projected audit JSON value"
        )
    )]
    fn only_a_valid_trace_prefix_and_safe_decision_fields_leave_the_audit_stream() {
        let mut record = decision(DecisionOutcome::Deny, "models", "worker-c");
        record.trace_id = Some("0123456789abcdef1111111111111111".into());
        record.request_id = Some("private".into());
        let render = |r: &AuditRecord| json!(project(r, "tenant", &rule_id("first")).unwrap());
        let row = render(&record);
        assert_eq!(
            row,
            json!({
                "agent": "worker-c", "decision": "deny", "operation": "models",
                "occurredAt": row["occurredAt"], "trace": "0123456789abcdef",
            })
        );
        for trace in ["untrusted", "00000000000000000000000000000000"] {
            record.trace_id = Some(trace.into());
            assert!(render(&record).get("trace").is_none());
        }
    }
}
