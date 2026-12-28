use serde_json::{Map, Value};
use trogonai_proto::teams::{ReadChannelResponse, WorkView};

pub(crate) fn channel_page(response: ReadChannelResponse) -> Value {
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
    Value::Object(Map::from_iter([
        ("revision".into(), response.revision.into()),
        ("joined".into(), response.joined.into()),
        ("archived".into(), response.archived.into()),
        ("cursor".into(), response.cursor.into()),
        ("posts".into(), Value::Array(posts)),
    ]))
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
