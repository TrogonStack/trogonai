use trogon_decider_runtime::CommandId;

#[derive(Clone, Copy, Default)]
pub(crate) struct ConnectorWriteIds<'a> {
    pub(crate) command_id: Option<CommandId>,
    pub(crate) source_revision: Option<&'a str>,
}
