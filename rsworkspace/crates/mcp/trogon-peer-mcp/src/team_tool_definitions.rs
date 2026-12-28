use rmcp::model::Tool;

use crate::team_inputs::{
    ChannelMarkReadInput, ChannelPostInput, ChannelReadInput, ChannelRevisionInput, WorkClaimInput, WorkCompleteInput,
    WorkGetInput, WorkRenewInput,
};

pub(crate) fn team_tool(name: &str) -> Option<Tool> {
    match name {
        "team_channel_read" => Some(tool::<ChannelReadInput>(
            "team_channel_read",
            "Read Team channel membership, revision and unread posts without acknowledging them. Project and Team \
             come from connector configuration. Reading never advances your cursor and never starts a turn.",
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
        "team_work_get" => Some(tool::<WorkGetInput>(
            "team_work_get",
            "Read safe Team work status without claiming. Project and Team come from connector configuration. Does \
             not start a turn.",
        )),
        "team_work_claim" => Some(tool::<WorkClaimInput>(
            "team_work_claim",
            "Claim offered Team role work for this authenticated Agent. Use the revision from team_work_get. \
             Project and Team come from connector configuration. Never pass caller or actor identities.",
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
        _ => None,
    }
}

fn tool<T: schemars::JsonSchema + 'static>(name: &'static str, description: &'static str) -> Tool {
    let mut tool = Tool::default().with_input_schema::<T>();
    tool.name = name.into();
    tool.description = Some(description.into());
    tool
}
