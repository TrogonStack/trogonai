mod route;
#[cfg(test)]
mod tests;

use crate::{
    Context, Principal, Stored,
    delivery::{self, Delivery},
    lifecycle::{self, Lifecycle},
    proof::{self, Proofs},
    valid_token,
    wire::{command::Action, decision::Outcome, fact::Value, proof_command::Action as A, *},
};
use anyhow::{Context as _, Result, bail, ensure};
use prost::Message;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default, Clone, Debug)]
pub struct Project {
    pub head: u64,
    pub position: u64,
    pub policy: String,
    pub route: Option<AuthorizeRoute>,
    completion: Option<(u64, CompleteDeployment)>,
    pub withdrawn: BTreeSet<String>,
    pub proofs: Proofs,
    pub lifecycle: Lifecycle,
    pub deliveries: BTreeMap<String, Delivery>,
    pub pins: BTreeMap<String, ObjectPin>,
    pub retired: BTreeSet<String>,
    pub receipts: Vec<Receipt>,
    versions: BTreeMap<(String, String), u64>,
    requests: BTreeMap<String, (Vec<u8>, usize)>,
    digest: Vec<u8>,
}

fn nonempty(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 1024 && !value.contains(char::is_control)
}

fn describe(value: &Value) -> Result<(&'static str, Vec<Work>)> {
    let name = match value {
        Value::ProjectRegistered(_) => "ProjectRegistered",
        Value::PolicyReplaced(_) => "PolicyReplaced",
        Value::EvidenceWithdrawn(_) => "EvidenceWithdrawn",
        Value::Proof(event) => {
            return Ok((
                proof::event_name(event).map_err(anyhow::Error::msg)?,
                proof::work(event),
            ));
        }
        Value::Lifecycle(event) => {
            return Ok((
                lifecycle::event_name(event).map_err(anyhow::Error::msg)?,
                lifecycle::work(event),
            ));
        }
        Value::DeliveryStarted(_) => "DeliveryStarted",
        Value::DeliveryUncertain(_) => "DeliveryUncertain",
        Value::RedeliveryAuthorized(_) => "RedeliveryAuthorized",
        Value::DeliverySettled(_) => "DeliverySettled",
        Value::RouteAuthorized(_) => "RouteAuthorized",
        Value::ObjectRetired(_) => "ObjectRetired",
    };
    Ok((name, vec![]))
}

impl Project {
    pub fn version(&self, kind: &str, key: &str) -> u64 {
        self.versions
            .get(&(kind.into(), key.into()))
            .copied()
            .unwrap_or_default()
    }

    pub fn replay(project: &str, records: &[Stored]) -> Result<Self> {
        let mut state = Self::default();
        for row in records {
            state.replay_one(project, row, Decision::decode(row.bytes.as_slice())?)?;
        }
        Ok(state)
    }

    pub(crate) fn replay_one(&mut self, project: &str, row: &Stored, d: Decision) -> Result<()> {
        ensure!(
            d.project == project && d.schema == 1 && d.encode_to_vec() == row.bytes,
            "wrong project, schema or encoding"
        );
        ensure!(
            row.sequence > self.head
                && d.previous_sequence == self.head
                && d.previous_digest == self.digest
                && d.position == self.position + 1,
            "incomplete or inconsistent project prefix"
        );
        ensure!(
            valid_token(&d.id) && d.intent.len() == 32 && !self.requests.contains_key(&d.id),
            "invalid or duplicate command"
        );
        let (kind, key) = subject(&d);
        ensure!(kind == row.kind && key == row.key, "subject mismatch");
        let receipt = self.apply(&d, row.sequence)?;
        self.requests.insert(d.id, (d.intent, self.receipts.len()));
        self.receipts.push(receipt);
        self.head = row.sequence;
        self.position = d.position;
        self.digest = Sha256::digest(&row.bytes).to_vec();
        Ok(())
    }

    pub fn restrictions(&self) -> BTreeSet<String> {
        let mut blocked = self.withdrawn.clone();
        self.proofs.restrict(&mut blocked, |id| self.lifecycle.claim_held(id));
        blocked
    }

    pub fn published(&self, claim: &str, subject: &str) -> bool {
        self.proofs.manifest(claim) == Some(subject)
            && !self.lifecycle.claim_held(claim)
            && self.proofs.published(claim, &self.restrictions(), &self.policy)
    }

    pub(crate) fn lookup(&self, id: &str, intent: &[u8]) -> Result<Option<Receipt>> {
        if let Some((old, index)) = self.requests.get(id) {
            ensure!(old == intent, "command ID reused with different intent");
            return Ok(Some(self.receipts[*index].clone()));
        }
        Ok(None)
    }

    fn decide(&self, ctx: &Context<'_>, cmd: &Command, action: &Action) -> Result<Value, String> {
        if cmd.expected_version != self.version(ctx.kind, ctx.key) {
            return Err("version conflict".into());
        }
        if self.policy.is_empty() && !matches!(action, Action::RegisterProject(_)) {
            return Err("unregistered project".into());
        }
        for pin in &cmd.pins {
            if self.retired.contains(&pin.generation)
                || self.withdrawn.contains(&pin.digest)
                || self.pins.get(&pin.generation).is_some_and(|prior| prior != pin)
            {
                return Err("invalid evidence pin".into());
            }
        }
        let published = |claim: &str, subject: &str| self.published(claim, subject);
        match action {
            Action::RegisterProject(p)
                if self.policy.is_empty() && nonempty(&p.name) && nonempty(&p.source_scope) && nonempty(&p.policy) =>
            {
                Ok(Value::ProjectRegistered(p.clone()))
            }
            Action::ReplacePolicy(p)
                if self.policy == p.previous
                    && nonempty(&p.policy)
                    && p.previous != p.policy
                    && nonempty(&p.reason)
                    && !self.withdrawn.contains(&p.policy) =>
            {
                Ok(Value::PolicyReplaced(p.clone()))
            }
            Action::WithdrawEvidence(p)
                if nonempty(&p.target) && nonempty(&p.reason) && !self.withdrawn.contains(&p.target) =>
            {
                Ok(Value::EvidenceWithdrawn(p.clone()))
            }
            Action::Proof(p) => {
                let action = p.action.as_ref().ok_or("missing proof action")?;
                if matches!(action, A::AcceptClaim(_) | A::PublishGuarantee(_)) && self.lifecycle.claim_held(ctx.key) {
                    return Err("claim under investigation".into());
                }
                let required = match action {
                    A::SubmitWork(p) => Some(&p.artifact),
                    A::RecordSupport(p) => Some(&p.receipt),
                    A::RecordRefutation(p) => Some(&p.receipt),
                    _ => None,
                };
                if required.is_some_and(|digest| !cmd.pins.iter().any(|pin| &pin.digest == digest)) {
                    return Err("missing verified object for artifact or receipt".into());
                }
                self.proofs.decide(ctx, p).map(Value::Proof)
            }
            Action::Lifecycle(p) => {
                let action = p.action.as_ref().ok_or("missing lifecycle action")?;
                if delivery::prerequisite(action)
                    .is_some_and(|op| !self.deliveries.get(op).is_some_and(Delivery::accepted))
                {
                    return Err("provider delivery has no confirmed acceptance".into());
                }
                self.lifecycle.decide(ctx, p, &published).map(Value::Lifecycle)
            }
            Action::AuthorizeRoute(p) => {
                self.validate_route(ctx, p, &cmd.pins)?;
                Ok(Value::RouteAuthorized(p.clone()))
            }
            Action::RetireObject(p)
                if p.object
                    .as_ref()
                    .is_some_and(|pin| pin.generation == ctx.key && !self.pins.contains_key(ctx.key))
                    && cmd.pins.is_empty()
                    && p.policy == self.policy
                    && !self.retired.contains(ctx.key)
                    && p.staging_expires > 0
                    && p.staging_expires <= ctx.now
                    && nonempty(&p.eligibility_proof) =>
            {
                Ok(Value::ObjectRetired(p.clone()))
            }
            _ if ctx.kind == "delivery" => self.deliveries.get(ctx.key).ok_or("unknown operation")?.decide(
                ctx,
                action,
                self.lifecycle.dispatchable(ctx, ctx.key, &published),
            ),
            _ => Err("invalid transition or incomplete packet".into()),
        }
    }

    pub(crate) fn prepare(&self, auth: Principal<'_>, cmd: &Command, intent: Vec<u8>, now: u64) -> Result<Decision> {
        let ctx = Context {
            actor: auth.actor,
            role: auth.role,
            now,
            kind: &cmd.kind,
            key: &cmd.key,
            policy: &self.policy,
            withdrawn: &self.restrictions(),
            command_id: &cmd.id,
        };
        let current = self.version(&cmd.kind, &cmd.key);
        let mut d = Decision {
            schema: 1,
            project: cmd.project.clone(),
            id: cmd.id.clone(),
            kind: cmd.kind.clone(),
            key: cmd.key.clone(),
            actor: auth.actor.into(),
            role: auth.role.into(),
            intent,
            expected_version: cmd.expected_version,
            version: current,
            position: self.position + 1,
            previous_sequence: self.head,
            previous_digest: self.digest.clone(),
            decided_at: now,
            correlation: cmd.correlation.clone(),
            cause: cmd.cause.clone(),
            ..Default::default()
        };
        d.outcome = Some(
            match self.decide(&ctx, cmd, cmd.action.as_ref().context("missing action")?) {
                Ok(value) => {
                    d.version = current.checked_add(1).context("version overflow")?;
                    d.work = describe(&value)?.1;
                    d.pins = cmd.pins.clone();
                    Outcome::Accepted(Box::new(Fact { value: Some(value) }))
                }
                Err(reason) => Outcome::Refused(reason),
            },
        );
        Ok(d)
    }

    pub(crate) fn apply(&mut self, d: &Decision, sequence: u64) -> Result<Receipt> {
        let current = self.version(&d.kind, &d.key);
        let mut receipt = Receipt {
            id: d.id.clone(),
            version: d.version,
            position: d.position,
            sequence,
            ..Default::default()
        };
        let value = match d.outcome.as_ref().context("missing decision")? {
            Outcome::Refused(reason) => {
                ensure!(
                    !reason.is_empty() && d.version == current && d.work.is_empty() && d.pins.is_empty(),
                    "invalid refusal"
                );
                receipt.refusal = reason.clone();
                return Ok(receipt);
            }
            Outcome::Accepted(fact) => fact.value.as_ref().context("empty fact")?,
        };
        ensure!(
            current == d.expected_version && current.checked_add(1) == Some(d.version),
            "invalid target version"
        );
        let (name, work) = describe(value)?;
        ensure!(d.work == work, "inconsistent work");
        receipt.event = name.to_owned();
        let ctx = Context {
            actor: &d.actor,
            role: &d.role,
            now: d.decided_at,
            kind: &d.kind,
            key: &d.key,
            command_id: &d.id,
            policy: &self.policy,
            withdrawn: &self.restrictions(),
        };
        match value {
            Value::ProjectRegistered(p) if d.kind == "project" && d.key == "scope" && current == 0 => {
                self.policy = p.policy.clone()
            }
            Value::PolicyReplaced(p) if d.kind == "project" && d.key == "scope" && self.policy == p.previous => {
                self.policy = p.policy.clone()
            }
            Value::EvidenceWithdrawn(p) if d.kind == "project" && d.key == "scope" => {
                self.withdrawn.insert(p.target.clone());
            }
            Value::Proof(p) => {
                if matches!(
                    p.fact,
                    Some(proof_event::Fact::ClaimAccepted(_) | proof_event::Fact::GuaranteePublished(_))
                ) {
                    ensure!(!self.lifecycle.claim_held(ctx.key), "claim under investigation");
                }
                self.proofs.apply(&ctx, p).map_err(anyhow::Error::msg)?;
            }
            Value::RouteAuthorized(p) => {
                self.validate_route(&ctx, p, &d.pins).map_err(anyhow::Error::msg)?;
                self.route = Some(p.clone());
            }
            Value::Lifecycle(p) => {
                if d.id == "wf-complete"
                    && d.key == "scheduler"
                    && let Some(lifecycle_event::Fact::DeploymentCompleted(c)) = &p.fact
                {
                    self.completion = Some((d.position, c.clone()));
                }
                self.lifecycle.apply(&ctx, p).map_err(anyhow::Error::msg)?;
                for w in work {
                    let key = w.operation.clone();
                    ensure!(
                        self.deliveries.insert(key, Delivery::new(&d.id, w)).is_none(),
                        "reused operation"
                    )
                }
            }
            Value::ObjectRetired(p)
                if d.kind == "object"
                    && p.object.as_ref().is_some_and(|o| o.generation == d.key)
                    && !self.pins.contains_key(&d.key) =>
            {
                ensure!(self.retired.insert(d.key.clone()), "duplicate retirement");
            }
            Value::DeliveryStarted(_)
            | Value::DeliveryUncertain(_)
            | Value::RedeliveryAuthorized(_)
            | Value::DeliverySettled(_)
                if d.kind == "delivery" =>
            {
                self.deliveries
                    .get_mut(&d.key)
                    .context("no authorized delivery")?
                    .apply(value)?
            }
            _ => bail!("invalid fact owner"),
        }
        for pin in &d.pins {
            ensure!(!self.retired.contains(&pin.generation), "retired generation");
            ensure!(
                self.pins
                    .insert(pin.generation.clone(), pin.clone())
                    .is_none_or(|old| old == *pin),
                "changed object"
            );
        }
        self.versions.insert((d.kind.clone(), d.key.clone()), d.version);
        Ok(receipt)
    }
}

pub(crate) fn subject(d: &Decision) -> (&str, &str) {
    match d.outcome {
        Some(Outcome::Refused(_)) => ("result", &d.id),
        _ => (&d.kind, &d.key),
    }
}
