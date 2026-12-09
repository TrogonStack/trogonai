use super::{
    AccessContext, Board, BoardError, BoardEvent, BoardEventCase, BoardView, ChannelPath, Permission, board_event, v1,
};

impl BoardView {
    pub(super) fn enqueue_authorization_change(
        &mut self,
        change: &v1::AuthorizationChangePending,
    ) -> Result<(), BoardError> {
        if self.last_change_id.checked_add(1) != Some(change.change_id)
            || change.changes.is_empty()
            || !change.changes.iter().all(|event| {
                matches!(
                    event.event,
                    Some(
                        BoardEventCase::Granted(_)
                            | BoardEventCase::GrantBundleCreated(_)
                            | BoardEventCase::GrantBundleUpdated(_)
                            | BoardEventCase::Revoked(_)
                    )
                )
            })
        {
            return Err(BoardError::InvalidState);
        }
        self.pending_changes.insert(change.change_id, change.clone());
        self.last_change_id = change.change_id;
        Ok(())
    }
}

impl Board {
    pub fn after_pending_changes(&self) -> Result<Self, BoardError> {
        let mut projected = self.clone();
        projected.view.pending_changes.clear();
        for pending in self.view.pending_changes.values() {
            for event in &pending.changes {
                projected.apply(event).map_err(|_| BoardError::InvalidState)?;
            }
        }
        Ok(projected)
    }

    pub fn stage_authorization_change(&self, proposed: Vec<BoardEvent>) -> Result<Vec<BoardEvent>, BoardError> {
        if self.view.transfer_permits.is_empty() && self.view.pending_changes.is_empty() {
            return Ok(proposed);
        }
        let mut projected = self.after_pending_changes()?;
        for event in &proposed {
            projected.apply(event).map_err(|_| BoardError::InvalidState)?;
        }
        let mut conflicts = Vec::new();
        for permit in self.view.transfer_permits.values() {
            let caller = AccessContext::try_from(permit.caller.as_option().ok_or(BoardError::InvalidState)?)
                .map_err(|_| BoardError::InvalidState)?;
            let channel = ChannelPath::try_from(permit.channel.as_option().ok_or(BoardError::InvalidState)?)
                .map_err(|_| BoardError::InvalidState)?;
            if !projected.admits_transfer(&caller, &channel)
                || projected.references_unknown_group(self, &caller, &channel)
            {
                conflicts.push(permit.transfer_id.clone());
            }
        }
        if conflicts.is_empty() && self.view.pending_changes.is_empty() {
            return Ok(proposed);
        }
        Ok(vec![board_event(v1::AuthorizationChangePending {
            change_id: self
                .view
                .last_change_id
                .checked_add(1)
                .ok_or(BoardError::InvalidState)?,
            changes: proposed,
            conflicting_transfers: conflicts,
        })])
    }

    pub(super) fn references_unknown_group(
        &self,
        baseline: &Board,
        caller: &AccessContext,
        channel: &ChannelPath,
    ) -> bool {
        self.view
            .grant_entries()
            .filter(|entry| entry.pattern.specificity(channel).is_some())
            .filter_map(|entry| entry.grantee.membership_group())
            .any(|group| {
                !caller.groups.contains(group.as_ref())
                    && !baseline
                        .grantees()
                        .filter_map(|grantee| grantee.membership_group())
                        .any(|known| known == group)
            })
    }

    pub(super) fn admits_transfer(&self, caller: &AccessContext, channel: &ChannelPath) -> bool {
        let permissions = self.resolve(caller, channel).permissions;
        permissions.contains(&Permission::Read)
            && (permissions.contains(&Permission::Post) || permissions.contains(&Permission::Manage))
    }

    pub(super) fn admits_through_pending(
        &self,
        caller: &AccessContext,
        channel: &ChannelPath,
    ) -> Result<bool, BoardError> {
        let mut projected = self.clone();
        if !projected.admits_transfer(caller, channel) {
            return Ok(false);
        }
        for pending in self.view.pending_changes.values() {
            for event in &pending.changes {
                projected.apply(event).map_err(|_| BoardError::InvalidState)?;
            }
            if !projected.admits_transfer(caller, channel) || projected.references_unknown_group(self, caller, channel)
            {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
