use crate::{
    Context, valid_token,
    wire::{
        Work,
        command::Action,
        fact::Value,
        lifecycle_command::{self, Action::*},
    },
};
use prost::Message;
use serde::Serialize;
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Pending,
    Started { worker: String, cutoff: u64 },
    Uncertain,
    Settled { disposition: String, provider_ref: String },
}

#[derive(Clone, Debug, Serialize)]
pub struct Delivery {
    pub source: String,
    pub work: Work,
    pub digest: String,
    pub attempt: u64,
    pub status: Status,
}

impl Delivery {
    pub(crate) fn new(source: &str, work: Work) -> Self {
        let digest = hex::encode(Sha256::digest(work.encode_to_vec()));
        Self {
            source: source.to_owned(),
            work,
            digest,
            attempt: 0,
            status: Status::Pending,
        }
    }

    pub(crate) fn decide(&self, ctx: &Context<'_>, action: &Action, current: bool) -> Result<Value, String> {
        match action {
            Action::BeginDelivery(p)
                if matches!(self.status, Status::Pending)
                    && current
                    && p.source == self.source
                    && p.digest == self.digest
                    && p.worker == ctx.actor
                    && p.cutoff > ctx.now =>
            {
                Ok(Value::DeliveryStarted(p.clone()))
            }
            Action::FlagDeliveryUncertainty(p)
                if matches!(self.status, Status::Started { .. })
                    && p.attempt == self.attempt
                    && !p.reason.trim().is_empty() =>
            {
                Ok(Value::DeliveryUncertain(p.clone()))
            }
            Action::AuthorizeRedelivery(p)
                if matches!(self.status, Status::Uncertain)
                    && current
                    && p.attempt == self.attempt
                    && self.attempt < 3
                    && valid_token(&p.worker)
                    && p.cutoff > ctx.now
                    && !p.absence_ref.trim().is_empty()
                    && !p.fence_ref.trim().is_empty()
                    && !ctx.withdrawn.contains(&p.absence_ref)
                    && !ctx.withdrawn.contains(&p.fence_ref) =>
            {
                Ok(Value::RedeliveryAuthorized(p.clone()))
            }
            Action::SettleDelivery(p)
                if matches!(self.status, Status::Started { .. } | Status::Uncertain)
                    && p.attempt == self.attempt
                    && p.digest == self.digest
                    && !p.provider_ref.trim().is_empty()
                    && matches!(p.disposition.as_str(), "accepted" | "absent" | "refused") =>
            {
                Ok(Value::DeliverySettled(p.clone()))
            }
            _ => Err("delivery inactive, ambiguous or lacks current authority".into()),
        }
    }

    pub(crate) fn apply(&mut self, value: &Value) -> anyhow::Result<()> {
        self.status = match value {
            Value::DeliveryStarted(p) => Status::Started {
                worker: p.worker.clone(),
                cutoff: p.cutoff,
            },
            Value::RedeliveryAuthorized(p) => Status::Started {
                worker: p.worker.clone(),
                cutoff: p.cutoff,
            },
            Value::DeliveryUncertain(_) => Status::Uncertain,
            Value::DeliverySettled(p) => Status::Settled {
                disposition: p.disposition.clone(),
                provider_ref: p.provider_ref.clone(),
            },
            _ => anyhow::bail!("invalid delivery fact"),
        };
        if matches!(self.status, Status::Started { .. }) {
            self.attempt = self
                .attempt
                .checked_add(1)
                .ok_or_else(|| anyhow::anyhow!("attempt overflow"))?;
        }
        Ok(())
    }

    pub fn accepted(&self) -> bool {
        matches!(&self.status,Status::Settled{disposition,..} if disposition=="accepted")
    }
}

pub(crate) fn prerequisite(action: &lifecycle_command::Action) -> Option<&str> {
    Some(match action {
        LinkIssue(p) => &p.request_key,
        SubmitPatch(p) => &p.launch_key,
        RecordBuild(p) => &p.build_key,
        RecordActivation(p) => &p.operation,
        RecordProbe(p) => &p.operation,
        CompleteDeployment(p) => &p.operation,
        ConfirmContainment(p) => &p.operation,
        ConfirmFeedback(p) => &p.operation,
        _ => return None,
    })
}
