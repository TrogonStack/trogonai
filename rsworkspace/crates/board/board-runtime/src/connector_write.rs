use trogon_decider_runtime::CommandId;

#[derive(Clone, Copy, Default)]
pub(crate) struct ConnectorWriteIds {
    pub(crate) command_id: Option<CommandId>,
}
