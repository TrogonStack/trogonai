use serde::Deserialize;

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChannelListInput {
    #[schemars(
        range(min = 1, max = 128),
        description = "Optional channel page size; omit with after_channel_id absent for the legacy full list of at most 128. Must stay within 1..=128."
    )]
    pub(crate) page_size: Option<u32>,
    #[schemars(
        length(min = 1, max = 128),
        description = "Optional exclusive cursor from a prior team_channel_list next_after_channel_id; requires page_size."
    )]
    pub(crate) after_channel_id: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChannelReadInput {
    #[schemars(length(min = 1, max = 128), description = "Channel ID within the configured Team.")]
    pub(crate) channel: String,
    #[schemars(
        range(min = 1, max = 128),
        description = "Optional unread page size; defaults to 32 and must stay within 1..=128."
    )]
    pub(crate) limit: Option<u32>,
    #[schemars(
        range(min = 1),
        description = "Last post revision from the previous unread page. Reading does not mark posts read."
    )]
    pub(crate) after_revision: Option<u64>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChannelRevisionInput {
    #[schemars(length(min = 1, max = 128), description = "Channel ID within the configured Team.")]
    pub(crate) channel: String,
    #[schemars(
        range(min = 1),
        description = "Expected channel revision from a prior team_channel_read."
    )]
    pub(crate) revision: u64,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChannelMarkReadInput {
    #[schemars(length(min = 1, max = 128), description = "Channel ID within the configured Team.")]
    pub(crate) channel: String,
    #[schemars(
        range(min = 1),
        description = "Expected channel revision from a prior team_channel_read."
    )]
    pub(crate) revision: u64,
    #[schemars(
        range(min = 1),
        description = "Revision of the last displayed post; advances only this Agent's cursor."
    )]
    pub(crate) cursor: u64,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChannelPostInput {
    #[schemars(length(min = 1, max = 128), description = "Channel ID within the configured Team.")]
    pub(crate) channel: String,
    #[schemars(
        range(min = 1),
        description = "Expected channel revision from a prior team_channel_read."
    )]
    pub(crate) revision: u64,
    #[schemars(
        length(min = 1, max = 128),
        description = "Idempotency key for this post; reuse only to retry the same bytes."
    )]
    pub(crate) request_id: String,
    #[schemars(length(min = 1, max = 2048), description = "UTF-8 post body, at most 2048 bytes.")]
    pub(crate) text: String,
    #[schemars(
        length(min = 1, max = 128),
        description = "Optional message_id of the post being answered."
    )]
    pub(crate) reply_to: Option<String>,
    #[schemars(description = "Optional distinct member mentions; at most 128.")]
    pub(crate) mentions: Option<Vec<String>>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct WorkListInput {
    #[schemars(
        range(min = 1, max = 128),
        description = "Optional offer page size; omit with after_task_id absent for the legacy full list of at most 128. Must stay within 1..=128."
    )]
    pub(crate) page_size: Option<u32>,
    #[schemars(
        length(min = 1, max = 128),
        description = "Optional exclusive cursor from a prior team_work_list next_after_task_id; requires page_size."
    )]
    pub(crate) after_task_id: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct WorkGetInput {
    #[schemars(length(min = 1, max = 128), description = "Task ID of the work offer.")]
    pub(crate) task: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct WorkClaimInput {
    #[schemars(length(min = 1, max = 128), description = "Task ID of the work offer.")]
    pub(crate) task: String,
    #[schemars(range(min = 1), description = "Expected work revision from a prior team_work_get.")]
    pub(crate) revision: u64,
    #[schemars(length(min = 1, max = 128), description = "Role ID offered on the task.")]
    pub(crate) role: String,
    #[schemars(
        range(min = 0),
        description = "Optional requested claim budget; must not exceed the offer budget."
    )]
    pub(crate) budget: Option<u64>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct WorkRenewInput {
    #[schemars(length(min = 1, max = 128), description = "Task ID of the claimed work.")]
    pub(crate) task: String,
    #[schemars(range(min = 1), description = "Expected work revision from the current claim.")]
    pub(crate) revision: u64,
    #[schemars(range(min = 1), description = "Fencing token from the current claim.")]
    pub(crate) fencing_token: u64,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct WorkCompleteInput {
    #[schemars(length(min = 1, max = 128), description = "Task ID of the claimed work.")]
    pub(crate) task: String,
    #[schemars(range(min = 1), description = "Expected work revision from the current claim.")]
    pub(crate) revision: u64,
    #[schemars(range(min = 1), description = "Fencing token from the current claim.")]
    pub(crate) fencing_token: u64,
    #[schemars(length(min = 1, max = 128), description = "Result ID for this completion.")]
    pub(crate) result_id: String,
    #[schemars(length(min = 1, max = 128), description = "Correlation ID matching the offer.")]
    pub(crate) correlation_id: String,
    #[schemars(length(min = 1, max = 128), description = "Opaque evidence reference.")]
    pub(crate) evidence_ref: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct JobGetInput {
    #[schemars(length(min = 1, max = 128), description = "Job ID within the configured Team.")]
    pub(crate) job: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct JobSubmitStepResultInput {
    #[schemars(length(min = 1, max = 128), description = "Job ID within the configured Team.")]
    pub(crate) job: String,
    #[schemars(range(min = 1), description = "Expected job revision from a prior team_job_get.")]
    pub(crate) revision: u64,
    #[schemars(length(min = 1, max = 128), description = "Step ID assigned to this Agent.")]
    pub(crate) step_id: String,
    #[schemars(length(min = 1, max = 128), description = "Result ID for this step submission.")]
    pub(crate) result_id: String,
    #[schemars(length(min = 1, max = 128), description = "Opaque evidence reference.")]
    pub(crate) evidence_ref: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct JobSubmitReviewInput {
    #[schemars(length(min = 1, max = 128), description = "Job ID within the configured Team.")]
    pub(crate) job: String,
    #[schemars(range(min = 1), description = "Expected job revision from a prior team_job_get.")]
    pub(crate) revision: u64,
    #[schemars(length(min = 1, max = 128), description = "Panel ID this review belongs to.")]
    pub(crate) panel_id: String,
    #[schemars(
        length(min = 1, max = 128),
        description = "Review ID for this independent submission."
    )]
    pub(crate) review_id: String,
    #[schemars(length(min = 1, max = 128), description = "Opaque evidence reference.")]
    pub(crate) evidence_ref: String,
}
