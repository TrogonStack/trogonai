use super::{
    AccessContext, Board, BoardError, BoardEvent, BoardEventCase, BoardStateError, BoardView, ChannelPath, Grant,
    GrantBundle, Permission, board_event, v1,
};

#[derive(Debug, Clone, PartialEq)]
pub(super) enum AuthorizationChange {
    Grant(Grant),
    Bundle(GrantBundle),
    Revoke(String),
}

impl TryFrom<&BoardEventCase> for AuthorizationChange {
    type Error = BoardStateError;

    fn try_from(event: &BoardEventCase) -> Result<Self, Self::Error> {
        match event {
            BoardEventCase::Granted(event) => Ok(Self::Grant(
                event
                    .grant
                    .as_option()
                    .ok_or(BoardStateError::MissingField("granted.grant"))?
                    .try_into()?,
            )),
            BoardEventCase::GrantBundleCreated(event) => Self::bundle(event.grant.as_option()),
            BoardEventCase::GrantBundleUpdated(event) => Self::bundle(event.grant.as_option()),
            BoardEventCase::Revoked(event) => Ok(Self::Revoke(event.grant_id.clone())),
            _ => Err(BoardStateError::InvalidAuthorizationChange),
        }
    }
}

impl AuthorizationChange {
    fn bundle(value: Option<&v1::GrantBundle>) -> Result<Self, BoardStateError> {
        let grant = GrantBundle::try_from(value.ok_or(BoardStateError::MissingField("grant_bundle.grant"))?)?;
        grant.validate()?;
        Ok(Self::Bundle(grant))
    }

    pub(super) fn apply(self, view: &mut BoardView) {
        match self {
            Self::Grant(grant) => {
                view.grants.insert(grant.id.clone(), grant);
            }
            Self::Bundle(grant) => {
                view.grants.remove(&grant.id);
                view.grant_bundles.insert(grant.id.clone(), grant);
            }
            Self::Revoke(id) => {
                view.grants.remove(&id);
                view.grant_bundles.remove(&id);
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct PendingChange {
    pub(super) raw: v1::AuthorizationChangePending,
    changes: Vec<AuthorizationChange>,
}

impl TryFrom<&v1::AuthorizationChangePending> for PendingChange {
    type Error = BoardStateError;

    fn try_from(pending: &v1::AuthorizationChangePending) -> Result<Self, Self::Error> {
        if pending.change_id == 0 || pending.changes.is_empty() {
            return Err(BoardStateError::InvalidAuthorizationChange);
        }
        let changes = pending
            .changes
            .iter()
            .map(|event| {
                AuthorizationChange::try_from(
                    event
                        .event
                        .as_ref()
                        .ok_or(BoardStateError::MissingField("pending change"))?,
                )
            })
            .collect::<Result<_, _>>()?;
        Ok(Self {
            raw: pending.clone(),
            changes,
        })
    }
}

impl PendingChange {
    pub(super) fn apply(&self, projected: &mut Board) {
        for change in &self.changes {
            change.clone().apply(&mut projected.view);
        }
        projected.state.take();
    }
}

impl BoardView {
    pub(super) fn enqueue_authorization_change(
        &mut self,
        change: &v1::AuthorizationChangePending,
    ) -> Result<(), BoardStateError> {
        if self.last_change_id.checked_add(1) != Some(change.change_id) {
            return Err(BoardStateError::InvalidAuthorizationChange);
        }
        self.pending_changes.insert(change.change_id, change.try_into()?);
        self.last_change_id = change.change_id;
        Ok(())
    }
}

impl Board {
    pub fn after_pending_changes(&self) -> Self {
        let mut projected = Self::from(self.view.clone());
        projected.view.pending_changes.clear();
        for pending in self.view.pending_changes.values() {
            pending.apply(&mut projected);
        }
        projected
    }

    pub fn stage_authorization_change(&self, proposed: Vec<BoardEvent>) -> Result<Vec<BoardEvent>, BoardError> {
        if self.view.transfer_permits.is_empty() && self.view.pending_changes.is_empty() {
            return Ok(proposed);
        }
        let mut projected = self.after_pending_changes();
        for event in &proposed {
            projected
                .apply(event)
                .map_err(|_| BoardError::InvalidAuthorizationChange)?;
        }
        let mut conflicts = Vec::new();
        for permit in self.view.transfer_permits.values() {
            if !projected.admits_transfer(&permit.caller, &permit.channel)
                || projected.references_unknown_group(self, &permit.caller, &permit.channel)
            {
                conflicts.push(permit.raw.transfer_id.clone());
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
                .ok_or(BoardError::AuthorizationChangeIdExhausted)?,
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

    pub(super) fn admits_through_pending(&self, caller: &AccessContext, channel: &ChannelPath) -> bool {
        let mut projected = Self::from(self.view.clone());
        if !projected.admits_transfer(caller, channel) {
            return false;
        }
        for pending in self.view.pending_changes.values() {
            pending.apply(&mut projected);
            if !projected.admits_transfer(caller, channel) || projected.references_unknown_group(self, caller, channel)
            {
                return false;
            }
        }
        true
    }
}
