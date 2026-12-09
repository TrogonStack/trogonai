use super::*;
use api::set_connector_source::Action;
use board_domain::{ConnectorKey, ConnectorSourceBinding, ConnectorSourceChange, ExternalChannel};
use board_runtime::access::Caller;

impl Gateway {
    pub(super) async fn connector_source_change(
        &self,
        board: &str,
        caller: &Caller,
        request: api::SetConnectorSource,
    ) -> RpcResult<b::BoardAction> {
        let action = request.action.ok_or_else(|| invalid("source action is required"))?;
        let (Action::Bind(input) | Action::Unbind(input)) = &action;
        let channel = input.channel.parse::<b::ChannelPath>().map_err(invalid)?;
        let state = self.store.board_state(board).await.map_err(service_error)?;
        if !caller.manages_connector_sync(&state, &channel) {
            return Err(denied());
        }
        let workload_id: b::PrincipalId = input.workload_id.clone().try_into().map_err(invalid)?;
        let key = ConnectorKey::try_from(input.key.clone()).map_err(invalid)?;
        let external = ExternalChannel::new(&key, input.external_channel.clone()).map_err(invalid)?;
        if matches!(action, Action::Bind(_)) {
            let connector = self
                .auth
                .assignment_identity(&self.store, board, &input.workload_id)
                .await?;
            if !connector
                .is_some_and(|identity| identity.access.principal == b::Principal::Workload(workload_id.clone()))
            {
                return Err(invalid("connector requires a verified workload"));
            }
        }
        let binding = ConnectorSourceBinding::new(channel, workload_id, external);
        Ok(b::BoardAction::SetConnectorSource(match action {
            Action::Bind(_) => ConnectorSourceChange::Bind(binding),
            Action::Unbind(_) => ConnectorSourceChange::Unbind(binding),
        }))
    }
}

pub(super) fn visible(board: &b::Board, caller: &b::AccessContext) -> Vec<api::ConnectorSourceBinding> {
    let board_access = board.resolve_board(caller).permissions;
    if !board_access.contains(&b::Permission::Read) || !board_access.contains(&b::Permission::Manage) {
        return Vec::new();
    }
    board
        .connector_sources()
        .filter(|binding| {
            let channel_access = board.resolve(caller, binding.channel()).permissions;
            channel_access.contains(&b::Permission::Read) && channel_access.contains(&b::Permission::Manage)
        })
        .map(|binding| api::ConnectorSourceBinding {
            channel: binding.channel().as_str().into(),
            workload_id: binding.workload_id().as_str().into(),
            key: binding.key().into(),
            external_channel: binding.external_channel().as_str().into(),
            ..Default::default()
        })
        .collect()
}
