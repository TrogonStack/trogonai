use rmcp::model::Tool;

use crate::team_inputs::{
    ChannelListInput, ChannelMarkReadInput, ChannelPostInput, ChannelReadInput, ChannelRevisionInput, JobGetInput,
    JobSubmitReviewInput, JobSubmitStepResultInput, WorkClaimInput, WorkCompleteInput, WorkGetInput, WorkListInput,
    WorkRenewInput,
};

pub(crate) fn team_tool(name: &str) -> Option<Tool> {
    match name {
        "team_channel_list" => Some(tool::<ChannelListInput>(
            "team_channel_list",
            "List authorized Team channel summaries for the configured Project and Team. Returns channel_id, \
             revision, joined and archived. Joined rows, including archived, may include unread_posts when the host \
             reports it. An omitted count is unknown. Excludes message content. next_after_channel_id appears \
             only when another page exists. Omit page_size for the legacy full list. Pass page_size (1..=128) to \
             page. after_channel_id is an exclusive cursor from a prior next_after_channel_id and requires page_size. \
             Does not start a turn or perform administration.",
        )),
        "team_channel_read" => Some(tool::<ChannelReadInput>(
            "team_channel_read",
            "Read Team channel membership, revision and unread posts without acknowledging them. Joined open channels \
             may include post_capacity as available, low, or exhausted when the host reports it. recovery_available is \
             true only on upgraded hosts for a frozen legacy channel past the original limit; it never grants joins or \
             new posts. Project and Team come from connector configuration. Pass the last post revision as \
             after_revision to read the next page. Reading never advances your cursor and never starts a turn.",
        )),
        "team_channel_join" => Some(tool::<ChannelRevisionInput>(
            "team_channel_join",
            "Join a Team channel as this authenticated Agent. Use the revision from team_channel_read. Project and \
             Team come from connector configuration.",
        )),
        "team_channel_leave" => Some(tool::<ChannelRevisionInput>(
            "team_channel_leave",
            "Leave a Team channel as this authenticated Agent. Use the revision from team_channel_read. Project and \
             Team come from connector configuration.",
        )),
        "team_channel_mark_read" => Some(tool::<ChannelMarkReadInput>(
            "team_channel_mark_read",
            "Advance only this Agent's channel cursor through a displayed post. Reading does not advance the cursor. \
             Project and Team come from connector configuration.",
        )),
        "team_channel_post" => Some(tool::<ChannelPostInput>(
            "team_channel_post",
            "Publish UTF-8 text to a Team channel. Retry with the same request_id, revision, text, reply_to and \
             mentions. Mentions are references and do not wake a turn. Project and Team come from connector \
             configuration. Never pass caller or actor identities.",
        )),
        "team_work_list" => Some(tool::<WorkListInput>(
            "team_work_list",
            "List eligible Team work offers for this authenticated Agent in the configured Project and Team. Returns \
             task_id, revision, role_id and offer_budget. The field private_only is true only on Session-bound private offers. \
             Those require the dedicated team-peer run-role worker. The generic team_work_claim cannot claim them. \
             next_after_task_id appears only when another page exists. Omit page_size for the legacy full list. Pass \
             page_size (1..=128) to page. The field after_task_id is an exclusive cursor from a prior next_after_task_id and \
             requires page_size. Does not claim work or start a turn.",
        )),
        "team_work_get" => Some(tool::<WorkGetInput>(
            "team_work_get",
            "Read safe Team work status without claiming. Project and Team come from connector configuration. Does \
             not start a turn.",
        )),
        "team_work_claim" => Some(tool::<WorkClaimInput>(
            "team_work_claim",
            "Claim offered Team role work for this authenticated Agent. Use the revision from team_work_get. Cannot \
             claim private_only offers. Those require the dedicated team-peer run-role worker. Project and Team come \
             from connector configuration. Never pass caller or actor identities.",
        )),
        "team_work_renew" => Some(tool::<WorkRenewInput>(
            "team_work_renew",
            "Renew a held Team work claim with its revision and fencing_token. Project and Team come from connector \
             configuration.",
        )),
        "team_work_complete" => Some(tool::<WorkCompleteInput>(
            "team_work_complete",
            "Complete held Team work with its revision, fencing_token and opaque result identifiers. Project and \
             Team come from connector configuration. Does not wake another Agent.",
        )),
        "team_job_get" => Some(tool::<JobGetInput>(
            "team_job_get",
            "Read safe Team job status without submitting results or reviews. Project and Team come from connector \
             configuration. Does not start a turn.",
        )),
        "team_job_submit_step_result" => Some(tool::<JobSubmitStepResultInput>(
            "team_job_submit_step_result",
            "Submit an assigned Team job step result for this authenticated Agent. Use the revision from \
             team_job_get. Project and Team come from connector configuration. Never pass caller or actor \
             identities.",
        )),
        "team_job_submit_review" => Some(tool::<JobSubmitReviewInput>(
            "team_job_submit_review",
            "Submit an independent Team job panel review for this authenticated Agent. Use the revision from \
             team_job_get. Project and Team come from connector configuration. Never pass caller or actor \
             identities.",
        )),
        _ => None,
    }
}

fn tool<T: schemars::JsonSchema + 'static>(name: &'static str, description: &'static str) -> Tool {
    let mut tool = Tool::default().with_input_schema::<T>();
    tool.name = name.into();
    tool.description = Some(description.into());
    tool
}
