use serde_json::{Map, Value};
use trogonai_proto::teams::{
    ChannelPostCapacity, JobDependency, JobDependencyTarget, JobPanelDef, JobPanelView, JobPlan, JobReviewView,
    JobStepDef, JobStepView, JobView, ListChannelsResponse, ListEligibleWorkResponse, ReadChannelResponse, WorkView,
};

use crate::PeerMcpError;
use crate::team_opaque::OpaqueId;

use crate::constants::MAX_LIST_ENTRIES;

fn channel_post_capacity(response: &ReadChannelResponse) -> Result<Option<&'static str>, PeerMcpError> {
    let Some(value) = response.post_capacity.as_ref() else {
        return Ok(None);
    };
    let capacity = value.as_known().ok_or(PeerMcpError::InvalidMetadata)?;
    let label = match capacity {
        ChannelPostCapacity::CHANNEL_POST_CAPACITY_AVAILABLE => "available",
        ChannelPostCapacity::CHANNEL_POST_CAPACITY_LOW => "low",
        ChannelPostCapacity::CHANNEL_POST_CAPACITY_EXHAUSTED => "exhausted",
        ChannelPostCapacity::CHANNEL_POST_CAPACITY_UNSPECIFIED => {
            return Err(PeerMcpError::InvalidMetadata);
        }
    };
    if response.joined != Some(true) || response.archived != Some(false) {
        return Err(PeerMcpError::InvalidMetadata);
    }
    Ok(Some(label))
}

pub(crate) fn channel_page(response: ReadChannelResponse) -> Result<Value, PeerMcpError> {
    let post_capacity = channel_post_capacity(&response)?;
    let posts = response
        .posts
        .into_iter()
        .map(|post| {
            Value::Object(Map::from_iter([
                ("revision".into(), post.revision.into()),
                ("message_id".into(), post.message_id.into()),
                ("sender".into(), post.sender.into()),
                ("text".into(), post.text.into()),
                ("reply_to".into(), post.reply_to.into()),
                ("mentions".into(), post.mentions.into()),
            ]))
        })
        .collect();
    let mut page = Map::from_iter([
        ("revision".into(), response.revision.into()),
        ("joined".into(), response.joined.into()),
        ("archived".into(), response.archived.into()),
        ("cursor".into(), response.cursor.into()),
        ("posts".into(), Value::Array(posts)),
    ]);
    if let Some(post_capacity) = post_capacity {
        page.insert("post_capacity".into(), post_capacity.into());
    }
    if let Some(successor) = response.successor_channel_id {
        page.insert("successor_channel_id".into(), successor.into());
    }
    if response.recovery_available == Some(true) {
        page.insert("recovery_available".into(), true.into());
    }
    Ok(Value::Object(page))
}

pub(crate) fn channel_summaries(response: ListChannelsResponse) -> Result<Value, PeerMcpError> {
    if response.channels.len() > MAX_LIST_ENTRIES {
        return Err(PeerMcpError::InvalidMetadata);
    }
    let mut channels = Vec::with_capacity(response.channels.len());
    let mut last_channel_id = None;
    for channel in response.channels {
        let channel_id = OpaqueId::new(channel.channel_id.ok_or(PeerMcpError::InvalidMetadata)?)
            .map_err(|_| PeerMcpError::InvalidMetadata)?
            .into_string();
        if last_channel_id.as_ref().is_some_and(|previous| previous >= &channel_id) {
            return Err(PeerMcpError::InvalidMetadata);
        }
        last_channel_id = Some(channel_id.clone());
        let revision = channel
            .revision
            .filter(|n| *n > 0)
            .ok_or(PeerMcpError::InvalidMetadata)?;
        let joined = channel.joined.ok_or(PeerMcpError::InvalidMetadata)?;
        let archived = channel.archived.ok_or(PeerMcpError::InvalidMetadata)?;
        let mut row = Map::from_iter([
            ("channel_id".into(), channel_id.into()),
            ("revision".into(), revision.into()),
            ("joined".into(), joined.into()),
            ("archived".into(), archived.into()),
        ]);
        if let Some(count) = channel.unread_posts {
            let minimum = if archived { 3 } else { 2 };
            if !joined || revision < u64::from(count) + minimum {
                return Err(PeerMcpError::InvalidMetadata);
            }
            row.insert("unread_posts".into(), count.into());
        }
        channels.push(Value::Object(row));
    }
    let mut page = Map::from_iter([("channels".into(), Value::Array(channels))]);
    if let Some(next) = response.next_after_channel_id {
        let next = OpaqueId::new(next)
            .map_err(|_| PeerMcpError::InvalidMetadata)?
            .into_string();
        if last_channel_id.as_deref() != Some(next.as_str()) {
            return Err(PeerMcpError::InvalidMetadata);
        }
        page.insert("next_after_channel_id".into(), next.into());
    }
    Ok(Value::Object(page))
}

pub(crate) fn revision_page(revision: Option<u64>) -> Value {
    Value::Object(Map::from_iter([("revision".into(), revision.into())]))
}

pub(crate) fn post_page(revision: Option<u64>, message_id: Option<String>) -> Value {
    Value::Object(Map::from_iter([
        ("revision".into(), revision.into()),
        ("message_id".into(), message_id.into()),
    ]))
}

pub(crate) fn work_page(work: WorkView) -> Value {
    let mut page = Map::from_iter([
        ("task_id".into(), Value::from(work.task_id)),
        ("revision".into(), Value::from(work.revision)),
        ("status".into(), Value::from(work.status)),
        ("offer_id".into(), Value::from(work.offer_id)),
        ("role_id".into(), Value::from(work.role_id)),
        ("correlation_id".into(), Value::from(work.correlation_id)),
        ("evidence_ref".into(), Value::from(work.evidence_ref)),
        (
            "required_capabilities".into(),
            Value::Array(work.required_capabilities.into_iter().map(Value::String).collect()),
        ),
        ("offer_budget".into(), Value::from(work.offer_budget)),
        ("fencing_token".into(), Value::from(work.fencing_token)),
        ("holder_id".into(), Value::from(work.holder_id)),
        ("result_id".into(), Value::from(work.result_id)),
        ("result_correlation_id".into(), Value::from(work.result_correlation_id)),
        ("result_evidence_ref".into(), Value::from(work.result_evidence_ref)),
    ]);
    if let Some(expiry) = work.claim_expires_at_ms {
        page.insert("claim_expires_at_ms".into(), expiry.into());
    }
    if let Some(budget) = work.claim_budget {
        page.insert("claim_budget".into(), budget.into());
    }
    Value::Object(page)
}

pub(crate) fn offers_page(response: ListEligibleWorkResponse) -> Result<Value, PeerMcpError> {
    if response.offers.len() > MAX_LIST_ENTRIES {
        return Err(PeerMcpError::InvalidMetadata);
    }
    let mut offers = Vec::with_capacity(response.offers.len());
    let mut last_task_id = None;
    for offer in response.offers {
        let task_id = OpaqueId::new(offer.task_id.ok_or(PeerMcpError::InvalidMetadata)?)
            .map_err(|_| PeerMcpError::InvalidMetadata)?
            .into_string();
        last_task_id = Some(task_id.clone());
        let role_id = OpaqueId::new(offer.role_id.ok_or(PeerMcpError::InvalidMetadata)?)
            .map_err(|_| PeerMcpError::InvalidMetadata)?;
        let mut row = Map::from_iter([
            ("task_id".into(), task_id.into()),
            (
                "revision".into(),
                offer
                    .revision
                    .filter(|n| *n > 0)
                    .ok_or(PeerMcpError::InvalidMetadata)?
                    .into(),
            ),
            ("role_id".into(), role_id.into_string().into()),
            (
                "offer_budget".into(),
                offer
                    .offer_budget
                    .filter(|n| *n > 0)
                    .ok_or(PeerMcpError::InvalidMetadata)?
                    .into(),
            ),
        ]);
        if offer.private_only == Some(true) {
            row.insert("private_only".into(), true.into());
        }
        offers.push(Value::Object(row));
    }
    let mut page = Map::from_iter([("offers".into(), Value::Array(offers))]);
    if let Some(next) = response.next_after_task_id {
        let next = OpaqueId::new(next)
            .map_err(|_| PeerMcpError::InvalidMetadata)?
            .into_string();
        if last_task_id.as_deref() != Some(next.as_str()) {
            return Err(PeerMcpError::InvalidMetadata);
        }
        page.insert("next_after_task_id".into(), next.into());
    }
    Ok(Value::Object(page))
}

fn dependency(dep: JobDependency) -> Value {
    match dep.target {
        Some(JobDependencyTarget::StepId(id)) => Value::Object(Map::from_iter([("step_id".into(), id.into())])),
        Some(JobDependencyTarget::PanelId(id)) => Value::Object(Map::from_iter([("panel_id".into(), id.into())])),
        None => Value::Null,
    }
}

fn step_def(step: JobStepDef) -> Value {
    Value::Object(Map::from_iter([
        ("step_id".into(), Value::from(step.step_id)),
        ("assignee_agent_id".into(), Value::from(step.assignee_agent_id)),
        (
            "depends_on".into(),
            Value::Array(step.depends_on.into_iter().map(dependency).collect()),
        ),
    ]))
}

fn panel_def(panel: JobPanelDef) -> Value {
    Value::Object(Map::from_iter([
        ("panel_id".into(), Value::from(panel.panel_id)),
        (
            "required_reviewer_ids".into(),
            Value::Array(panel.required_reviewer_ids.into_iter().map(Value::String).collect()),
        ),
        ("quorum".into(), Value::from(panel.quorum)),
        (
            "depends_on".into(),
            Value::Array(panel.depends_on.into_iter().map(dependency).collect()),
        ),
    ]))
}

fn plan_page(plan: JobPlan) -> Value {
    Value::Object(Map::from_iter([
        ("request_id".into(), Value::from(plan.request_id)),
        (
            "steps".into(),
            Value::Array(plan.steps.into_iter().map(step_def).collect()),
        ),
        (
            "panels".into(),
            Value::Array(plan.panels.into_iter().map(panel_def).collect()),
        ),
    ]))
}

fn step_page(step: JobStepView) -> Value {
    Value::Object(Map::from_iter([
        ("step_id".into(), Value::from(step.step_id)),
        ("assignee_agent_id".into(), Value::from(step.assignee_agent_id)),
        ("status".into(), Value::from(step.status)),
        ("result_id".into(), Value::from(step.result_id)),
        ("evidence_ref".into(), Value::from(step.evidence_ref)),
    ]))
}

fn review_page(review: JobReviewView) -> Value {
    Value::Object(Map::from_iter([
        ("reviewer_id".into(), Value::from(review.reviewer_id)),
        ("review_id".into(), Value::from(review.review_id)),
        ("evidence_ref".into(), Value::from(review.evidence_ref)),
    ]))
}

fn panel_page(panel: JobPanelView) -> Value {
    Value::Object(Map::from_iter([
        ("panel_id".into(), Value::from(panel.panel_id)),
        (
            "required_reviewer_ids".into(),
            Value::Array(panel.required_reviewer_ids.into_iter().map(Value::String).collect()),
        ),
        ("quorum".into(), Value::from(panel.quorum)),
        ("status".into(), Value::from(panel.status)),
        (
            "reviews".into(),
            Value::Array(panel.reviews.into_iter().map(review_page).collect()),
        ),
    ]))
}

pub(crate) fn job_page(job: JobView) -> Value {
    let plan = job.plan.into_option().map_or(Value::Null, plan_page);
    Value::Object(Map::from_iter([
        ("job_id".into(), Value::from(job.job_id)),
        ("revision".into(), Value::from(job.revision)),
        ("status".into(), Value::from(job.status)),
        ("plan".into(), plan),
        (
            "steps".into(),
            Value::Array(job.steps.into_iter().map(step_page).collect()),
        ),
        (
            "panels".into(),
            Value::Array(job.panels.into_iter().map(panel_page).collect()),
        ),
    ]))
}

#[cfg(test)]
mod tests;
