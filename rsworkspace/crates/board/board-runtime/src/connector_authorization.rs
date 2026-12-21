use anyhow::{Result, ensure};
use board_domain::{
    board::{ChannelPath, ConnectorKey, Principal, PrincipalId},
    thread::ConnectorOrigin,
};

use crate::{
    Store,
    caller::{AccessError, Caller},
};

pub(crate) fn owner(caller: &Caller) -> Result<&PrincipalId> {
    let Principal::Workload(owner) = &caller.access.principal else {
        return Err(AccessError::Denied.into());
    };
    ensure!(
        caller.profile.is_none() && caller.access.delegated_cap.is_none(),
        AccessError::Denied
    );
    Ok(owner)
}

pub(crate) fn validate_origin_for_import(
    origin: &ConnectorOrigin,
    key: &ConnectorKey,
    from: Option<&str>,
) -> Result<()> {
    ensure!(
        from == Some(key.as_str()),
        crate::InvalidRequest("an origin requires its source sync key")
    );
    ensure!(
        origin.subthread().is_none_or(|subthread| {
            subthread
                .strip_prefix(origin.thread())
                .is_some_and(|suffix| suffix.starts_with(':'))
        }),
        crate::InvalidRequest("subthread must be in its origin thread")
    );
    Ok(())
}

impl Store {
    pub(crate) async fn authorize_connector_owner(
        &self,
        board: &str,
        caller: &Caller,
        key: &str,
    ) -> Result<ConnectorKey> {
        ensure!(
            matches!(caller.access.principal, board_domain::board::Principal::Workload(_))
                && caller.profile.is_none()
                && caller.access.delegated_cap.is_none(),
            AccessError::Denied
        );
        let key: ConnectorKey = key.to_owned().try_into()?;
        let registered = self
            .pull_watchers()
            .await?
            .snapshot(board, &caller.access.principal)
            .await?;
        ensure!(
            registered
                .registration()
                .is_some_and(|registration| registration.sync().iter().any(|entry| entry.key == key.as_str())),
            AccessError::Denied
        );
        Ok(key)
    }

    pub(crate) async fn authorize_connector(
        &self,
        board: &str,
        caller: &Caller,
        channel: &ChannelPath,
        key: &str,
    ) -> Result<ConnectorKey> {
        let key = self.authorize_connector_owner(board, caller, key).await?;
        ensure!(
            caller.can_sync(&self.board_state(board).await?, channel, key.as_str()),
            AccessError::Denied
        );
        Ok(key)
    }
}
