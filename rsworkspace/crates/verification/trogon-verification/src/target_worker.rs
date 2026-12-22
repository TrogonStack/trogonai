//! Operator-side target delivery. Each invocation addresses one recorded operation.
use crate::{
    Context, Journal, Principal, Project, Service,
    delivery::Status,
    jetstream::JetStreamJournal,
    lifecycle::probe_operation,
    now,
    target::LocalTarget,
    wire::{command::Action, decision::Outcome, fact::Value, lifecycle_event::Fact as Event, *},
};
use anyhow::{Context as _, Result, bail, ensure};
use prost::Message;
use sha2::{Digest, Sha256};
use std::{fs, path::Path};
use uuid::Uuid;

struct Input {
    target: String,
    command: Event,
    start: Option<StartDeployment>,
    plan: Option<ReleasePlan>,
    approval: Option<ApproveRelease>,
}

impl Input {
    fn resolve(records: &[crate::Stored], source: &str) -> Result<Self> {
        let mut facts = Vec::new();
        for record in records {
            let row = Decision::decode(record.bytes.as_slice())?;
            if let Some(Outcome::Accepted(fact)) = row.outcome
                && let Some(Value::Lifecycle(event)) = fact.value
            {
                facts.push((row.key, row.id.clone(), event.fact.context("empty event")?));
            }
            if row.id == source {
                break;
            }
        }
        let (target, id, command) = facts.pop().context("missing work source")?;
        ensure!(id == source, "missing target intent");
        let start = facts.iter().rev().find_map(|(key, _, event)| match event {
            Event::DeploymentStarted(start) if key == &target => Some(start.clone()),
            _ => None,
        });
        let mut plan = None;
        let mut approval = None;
        if let Some(start) = &start {
            for (key, _, event) in facts {
                if key != start.release_id {
                    continue;
                }
                match event {
                    Event::BuildRequested(p) => plan = p.plan,
                    Event::RollbackRequested(p) => plan = p.plan,
                    Event::ReleaseApproved(p) => approval = Some(p),
                    _ => {}
                }
            }
        }
        Ok(Self {
            target,
            command,
            start,
            plan,
            approval,
        })
    }

    fn check(&self, operation: &str, receipt: &TargetReceipt) -> Result<()> {
        let start = self.start.as_ref().context("missing deployment")?;
        ensure!(
            receipt.target_id == self.target
                && receipt.generation == start.generation
                && receipt.operation == operation,
            "wrong installation receipt"
        );
        match &self.command {
            Event::ApplyAuthorized(_) => ensure!(receipt.phase == "installed", "missing install receipt"),
            Event::ActivationObserved(a) => ensure!(
                receipt.phase == "probed"
                    && a.deployment_ref == receipt.deployment_ref
                    && probe_operation(&a.operation, &receipt.slot) == operation,
                "probe mismatch"
            ),
            Event::TrafficAuthorized(t) => ensure!(
                receipt.phase == "routed" && t.deployment_ref == receipt.deployment_ref,
                "wrong route"
            ),
            Event::DeploymentHalted(_) => {
                ensure!(receipt.phase == "contained", "target not isolated");
                return Ok(());
            }
            _ => bail!("unexpected target operation"),
        }
        ensure!(
            receipt.artifact_ref == start.artifact_ref && receipt.authority_ref == start.approval_ref,
            "wrong artifact or approval"
        );
        Ok(())
    }

    fn run(&self, target: &LocalTarget, operation: &str, component: Option<&Path>) -> Result<TargetReceipt> {
        match &self.command {
            Event::ApplyAuthorized(apply) if apply.operation == operation => {
                let path = component.context("installation needs --component")?;
                ensure!(path.metadata()?.len() <= 64 << 20, "oversized component");
                target.install(
                    self.start.as_ref().context("missing generation")?,
                    self.plan.as_ref().context("missing release plan")?,
                    self.approval.as_ref().context("missing approval")?,
                    apply,
                    &fs::read(path)?,
                )
            }
            Event::ActivationObserved(activation) => {
                let slot = activation
                    .probe_slots
                    .iter()
                    .find(|slot| probe_operation(&activation.operation, slot) == operation)
                    .context("unknown probe slot")?;
                target.probe(activation.generation, slot)
            }
            Event::TrafficAuthorized(traffic) if traffic.operation == operation => target.route(traffic),
            Event::DeploymentHalted(halt) if halt.operation == operation => target.halt(halt),
            _ => bail!("operation does not address a local target"),
        }
    }
}

pub async fn deliver(
    store: &JetStreamJournal,
    project: &str,
    root: &Path,
    operation: &str,
    component: Option<&Path>,
) -> Result<TargetReceipt> {
    let records = store.read(project).await?;
    let state = Project::replay(project, &records)?;
    let delivery = state.deliveries.get(operation).context("unknown operation")?;
    ensure!(
        matches!(delivery.work.destination.as_str(), "runtime" | "probe"),
        "unsupported provider"
    );
    let input = Input::resolve(&records, &delivery.source)?;
    let target = LocalTarget::open(root, &input.target)?;
    let service = Service::new(store.clone());
    let envelope = |version: u64, action: Action| Command {
        project: project.into(),
        id: Uuid::new_v4().simple().to_string(),
        kind: "delivery".into(),
        key: operation.into(),
        expected_version: version,
        correlation: operation.into(),
        cause: delivery.source.clone(),
        action: Some(action),
        pins: vec![],
    };
    let worker = "scheduler-target";
    let version = state.version("delivery", operation);
    let (receipt, attempt) = match &delivery.status {
        Status::Pending => {
            ensure!(
                target.receipt(operation)?.is_none(),
                "operation already exists at target"
            );
            if let Event::ApplyAuthorized(_) = input.command {
                let path = component.context("installation needs --component")?;
                ensure!(path.metadata()?.len() <= 64 << 20, "oversized component");
                let start = input.start.as_ref().context("missing deployment")?;
                ensure!(
                    hex::encode(Sha256::digest(fs::read(path)?)) == start.artifact_ref,
                    "component differs from the approved bytes"
                );
            }
            let cutoff = now()?.checked_add(300).context("clock overflow")?;
            let cmd = envelope(
                version,
                Action::BeginDelivery(BeginDelivery {
                    source: delivery.source.clone(),
                    digest: delivery.digest.clone(),
                    worker: worker.into(),
                    cutoff,
                }),
            );
            let begun = service
                .submit(
                    Principal {
                        project,
                        actor: worker,
                        role: "dispatcher",
                    },
                    &cmd,
                )
                .await?;
            ensure!(begun.event == "DeliveryStarted", "operation denied: {}", begun.refusal);
            let fresh = service.load(project).await?;
            let current = fresh.deliveries.get(operation).context("missing delivery")?;
            let ctx = Context {
                actor: worker,
                role: "dispatcher",
                now: now()?,
                kind: "delivery",
                key: operation,
                command_id: &cmd.id,
                policy: &fresh.policy,
                withdrawn: &fresh.withdrawn,
            };
            ensure!(
                fresh.version("delivery", operation) == begun.version
                    && ctx.now < cutoff
                    && fresh
                        .lifecycle
                        .dispatchable(&ctx, operation, &|claim, subject| fresh.published(claim, subject)),
                "authority changed, reconcile before retry"
            );
            (input.run(&target, operation, component)?, current.attempt)
        }
        Status::Settled {
            disposition,
            provider_ref,
        } => {
            let prior = target.receipt(operation)?.context("missing target receipt")?;
            ensure!(
                disposition == "accepted" && provider_ref == &prior.evidence_ref,
                "provider settlement mismatch"
            );
            input.check(operation, &prior)?;
            return Ok(prior);
        }
        Status::Started { .. } | Status::Uncertain => {
            let prior = target
                .receipt(operation)?
                .context("uncertain operation, reconcile and fence the previous attempt before any retry")?;
            (prior, delivery.attempt)
        }
    };
    input.check(operation, &receipt)?;
    let state = service.load(project).await?;
    let cmd = envelope(
        state.version("delivery", operation),
        Action::SettleDelivery(SettleDelivery {
            attempt,
            provider_ref: receipt.evidence_ref.clone(),
            digest: delivery.digest.clone(),
            disposition: "accepted".into(),
        }),
    );
    let settled = service
        .submit(
            Principal {
                project,
                actor: worker,
                role: "reconciler",
            },
            &cmd,
        )
        .await?;
    ensure!(settled.event == "DeliverySettled", "settlement requires reconciliation");
    Ok(receipt)
}
