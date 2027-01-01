use super::{ConnectorDeliveryActionCase, ConversationActionCase, TaskEventCase, TaskStatusCase, ThreadChangeCase, v1};

impl v1::ConversationAction {
    pub fn message<'a>(&'a self, root: &'a str) -> &'a str {
        match self.action.as_ref() {
            Some(ConversationActionCase::Lock(_) | ConversationActionCase::Unlock(_)) | None => root,
            Some(ConversationActionCase::Pin(pin)) => &pin.message,
            Some(ConversationActionCase::Unpin(unpin)) => &unpin.message,
            Some(ConversationActionCase::AddReaction(reaction)) => &reaction.message,
            Some(ConversationActionCase::RemoveReaction(reaction)) => &reaction.message,
        }
    }

    pub fn needs_management(&self) -> bool {
        matches!(
            self.action.as_ref(),
            Some(
                ConversationActionCase::Lock(_)
                    | ConversationActionCase::Unlock(_)
                    | ConversationActionCase::Pin(_)
                    | ConversationActionCase::Unpin(_)
            )
        )
    }
}

impl v1::ThreadEvent {
    pub fn actor_profile(&self) -> Option<&v1::ActorProfile> {
        self.actor_profile.as_option()
    }

    pub fn sync_from(&self) -> Option<&v1::ConnectorKey> {
        self.sync_from.as_option()
    }

    pub fn connector_actor(&self) -> Option<&v1::ConnectorActor> {
        self.connector_actor.as_option()
    }

    pub fn change(&self) -> Option<&v1::ThreadChange> {
        self.change.as_option()
    }

    pub fn completed_mut(&mut self) -> Option<&mut v1::TaskCompletedEvent> {
        let ThreadChangeCase::Task(change) = self.change.as_option_mut()?.change.as_mut()? else {
            return None;
        };
        match change.event.as_option_mut()?.event.as_mut()? {
            TaskEventCase::Completed(completed) => Some(completed),
            _ => None,
        }
    }

    pub fn message(&self) -> Option<&v1::Message> {
        self.message.as_option()
    }

    pub fn root_labels(&self) -> Option<&v1::Labels> {
        self.root_labels.as_option()
    }

    pub fn task(&self) -> Option<&v1::Task> {
        self.task.as_option()
    }

    pub fn receipt(&self) -> Option<&v1::Receipt> {
        self.receipt.as_option()
    }
}

impl v1::ThreadChange {
    pub fn case(&self) -> Option<&ThreadChangeCase> {
        self.change.as_ref()
    }

    pub fn collaboration_action(&self) -> Option<&v1::ConversationAction> {
        match self.case()? {
            ThreadChangeCase::Collaboration(change) => change.action.as_option(),
            _ => None,
        }
    }

    pub fn task_event(&self) -> Option<&v1::TaskEvent> {
        match self.case()? {
            ThreadChangeCase::Task(change) => change.event.as_option(),
            _ => None,
        }
    }

    pub fn delivery(&self) -> Option<&v1::ConnectorDelivery> {
        match self.case()? {
            ThreadChangeCase::ConnectorDelivery(change) => change.delivery.as_option(),
            _ => None,
        }
    }
}

impl v1::TaskEvent {
    pub fn case(&self) -> Option<&TaskEventCase> {
        self.event.as_ref()
    }
}

impl v1::TaskStatus {
    pub fn case(&self) -> Option<&TaskStatusCase> {
        self.state.as_ref()
    }

    pub fn as_str(&self) -> &'static str {
        match self.case() {
            Some(TaskStatusCase::Created(_)) => "created",
            Some(TaskStatusCase::Ready(_)) => "ready",
            Some(TaskStatusCase::Claimed(_)) => "claimed",
            Some(TaskStatusCase::Blocked(_)) => "blocked",
            Some(TaskStatusCase::Completed(_)) => "completed",
            Some(TaskStatusCase::Failed(_)) => "failed",
            Some(TaskStatusCase::Canceled(_)) => "canceled",
            None => "",
        }
    }

    pub fn terminal(&self) -> bool {
        matches!(
            self.case(),
            Some(TaskStatusCase::Completed(_) | TaskStatusCase::Failed(_) | TaskStatusCase::Canceled(_))
        )
    }

    pub fn is_created(&self) -> bool {
        matches!(self.case(), Some(TaskStatusCase::Created(_)))
    }

    pub fn is_ready(&self) -> bool {
        matches!(self.case(), Some(TaskStatusCase::Ready(_)))
    }

    pub fn is_claimed(&self) -> bool {
        matches!(self.case(), Some(TaskStatusCase::Claimed(_)))
    }

    pub fn is_completed(&self) -> bool {
        matches!(self.case(), Some(TaskStatusCase::Completed(_)))
    }

    pub fn is_canceled(&self) -> bool {
        matches!(self.case(), Some(TaskStatusCase::Canceled(_)))
    }
}

impl v1::Lease {
    pub fn held_by(&self, actor: &str, epoch: u64, now_ms: u64) -> bool {
        self.holder == actor && self.epoch == epoch && now_ms < self.expires_at_ms
    }
}

static DEFAULT_STATUS: v1::TaskStatus = v1::TaskStatus { state: None };

impl v1::Task {
    pub fn status(&self) -> &v1::TaskStatus {
        self.status.as_option().unwrap_or(&DEFAULT_STATUS)
    }

    pub fn queue_state_at(&self, now_ms: u64) -> &'static str {
        match self.status().case() {
            Some(TaskStatusCase::Created(_)) => "waiting",
            Some(TaskStatusCase::Claimed(claimed))
                if now_ms >= claimed.lease.as_option().map_or(0, |lease| lease.expires_at_ms) =>
            {
                if self.needs() == self.completed_needs() {
                    "ready"
                } else {
                    "waiting"
                }
            }
            _ => self.status().as_str(),
        }
    }

    pub fn attempts(&self) -> u64 {
        self.attempts
    }

    pub fn workload_only(&self) -> bool {
        self.workload_only
    }

    pub fn assignee(&self) -> Option<&str> {
        self.assignee.as_deref()
    }

    pub fn needs(&self) -> &[String] {
        self.needs.as_option().map_or(&[], |needs| &needs.values)
    }

    pub fn completed_needs(&self) -> &[String] {
        self.completed_needs.as_option().map_or(&[], |needs| &needs.values)
    }

    pub fn result(&self) -> Option<&str> {
        self.result.as_deref()
    }

    pub fn reason(&self) -> Option<&str> {
        match self.status().case() {
            Some(TaskStatusCase::Failed(failed)) => Some(&failed.reason),
            Some(TaskStatusCase::Canceled(_)) => self.cancel_reason.as_deref(),
            _ => None,
        }
    }

    pub fn block_kind(&self) -> Option<&str> {
        self.block_kind.as_deref()
    }

    pub fn can_claim(&self, actor: &str) -> bool {
        matches!(self.status().case(), Some(TaskStatusCase::Ready(_)))
            && self.assignee().is_none_or(|assignee| assignee == actor)
    }

    pub fn can_edit_needs(&self) -> bool {
        matches!(
            self.status().case(),
            Some(TaskStatusCase::Created(_) | TaskStatusCase::Ready(_) | TaskStatusCase::Blocked(_))
        )
    }

    pub fn redact_claim_token_hash(&mut self) {
        self.claim_token_hash = None;
    }
}

impl v1::ConnectorActor {
    pub fn handle(&self) -> &str {
        &self.handle
    }

    pub fn profile(&self) -> &v1::ActorProfile {
        self.profile.as_option().unwrap_or(&DEFAULT_ACTOR_PROFILE)
    }

    pub fn kind(&self) -> v1::ConnectorActorKind {
        self.kind.as_known().unwrap_or_default()
    }
}

static DEFAULT_ACTOR_PROFILE: v1::ActorProfile = v1::ActorProfile {
    name: String::new(),
    avatar: None,
    workflow_repository: None,
    workflow_repository_id: None,
};

impl v1::ActorProfile {
    pub fn with_workflow(details: Option<&Self>, repository: &str, repository_id: &str) -> Self {
        Self {
            name: details.map_or_else(|| repository.to_owned(), |details| details.name.clone()),
            avatar: details.and_then(|details| details.avatar.clone()),
            workflow_repository: Some(repository.to_owned()),
            workflow_repository_id: Some(repository_id.to_owned()),
        }
    }
}

impl v1::ConnectorOrigin {
    pub fn channel(&self) -> Option<&str> {
        self.channel.as_deref()
    }

    pub fn thread(&self) -> &str {
        &self.thread
    }

    pub fn subthread(&self) -> Option<&str> {
        self.subthread.as_deref()
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

impl v1::ConnectorTarget {
    pub fn as_str(&self) -> &str {
        &self.value
    }

    pub fn key(&self) -> &str {
        self.value.split_once(':').map_or("", |(key, _)| key)
    }
}

impl v1::Labels {
    pub fn into_map(self) -> std::collections::BTreeMap<String, String> {
        self.entries.into_iter().map(|entry| (entry.key, entry.value)).collect()
    }
}

impl FromIterator<(String, String)> for v1::Labels {
    fn from_iter<T: IntoIterator<Item = (String, String)>>(iter: T) -> Self {
        let mut labels = Self::new();
        for (key, value) in iter {
            labels.insert(key, value);
        }
        labels
    }
}

impl IntoIterator for v1::Labels {
    type Item = (String, String);
    type IntoIter = std::vec::IntoIter<(String, String)>;

    fn into_iter(self) -> Self::IntoIter {
        self.entries
            .into_iter()
            .map(|entry| (entry.key, entry.value))
            .collect::<Vec<_>>()
            .into_iter()
    }
}

impl<'a> IntoIterator for &'a v1::Labels {
    type Item = (&'a String, &'a String);
    type IntoIter = std::iter::Map<std::slice::Iter<'a, v1::Label>, fn(&'a v1::Label) -> (&'a String, &'a String)>;

    fn into_iter(self) -> Self::IntoIter {
        fn entry(label: &v1::Label) -> (&String, &String) {
            (&label.key, &label.value)
        }
        self.entries.iter().map(entry)
    }
}

#[derive(Debug, thiserror::Error)]
#[error("invalid connector target")]
pub struct ConnectorTargetError;

impl TryFrom<String> for v1::ConnectorTarget {
    type Error = ConnectorTargetError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        let (key, rest) = value.split_once(':').ok_or(ConnectorTargetError)?;
        if !(3..=300).contains(&value.encode_utf16().count())
            || rest.is_empty()
            || value.contains('\0')
            || !(1..=64).contains(&key.len())
            || !key
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return Err(ConnectorTargetError);
        }
        Ok(Self { value })
    }
}

impl From<v1::ConnectorTarget> for String {
    fn from(value: v1::ConnectorTarget) -> Self {
        value.value
    }
}

impl PartialOrd for v1::ConnectorTarget {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for v1::ConnectorTarget {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.value.cmp(&other.value)
    }
}

impl v1::ConnectorCopy {
    pub fn thread(&self) -> &v1::ConnectorTarget {
        self.thread.as_option().unwrap_or(&DEFAULT_CONNECTOR_TARGET)
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

static DEFAULT_CONNECTOR_TARGET: v1::ConnectorTarget = v1::ConnectorTarget { value: String::new() };

impl v1::ConnectorFiles {
    pub fn is_unspecified(&self) -> bool {
        self.status.as_known() == Some(v1::connector_files::Status::Unspecified)
    }

    pub fn as_wire(&self) -> Option<Option<Vec<String>>> {
        match self.status.as_known() {
            Some(v1::connector_files::Status::Unspecified) | None => None,
            Some(v1::connector_files::Status::Refused) => Some(None),
            Some(v1::connector_files::Status::Sent) => Some(Some(self.ids.clone())),
        }
    }
}

impl v1::ConnectorDelivery {
    pub fn owner(&self) -> &trogonai_board_proto::v1::PrincipalId {
        self.owner.as_option().unwrap_or(&DEFAULT_PRINCIPAL)
    }

    pub fn target(&self) -> &v1::ConnectorTarget {
        self.target.as_option().unwrap_or(&DEFAULT_CONNECTOR_TARGET)
    }

    pub fn action(&self) -> Option<&ConnectorDeliveryActionCase> {
        self.action.as_ref()
    }

    pub fn key(&self) -> &str {
        self.target().key()
    }
}

impl v1::ConnectorDeliveryState {
    pub fn is_empty(&self) -> bool {
        self.owners.is_empty()
    }

    pub fn targets(
        &self,
        owner: &trogonai_board_proto::v1::PrincipalId,
    ) -> std::collections::BTreeMap<v1::ConnectorTarget, v1::ConnectorTargetKind> {
        self.owners
            .iter()
            .find(|saved| saved.owner.as_option() == Some(owner))
            .map(|state| {
                state
                    .targets
                    .iter()
                    .filter_map(|entry| {
                        Some((
                            entry.target.as_option()?.clone(),
                            entry.state.as_option()?.kind.as_known().unwrap_or_default(),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn external(
        &self,
        owner: &trogonai_board_proto::v1::PrincipalId,
    ) -> std::collections::BTreeMap<v1::ConnectorTarget, v1::ConnectorTarget> {
        let Some(state) = self.owners.iter().find(|saved| saved.owner.as_option() == Some(owner)) else {
            return std::collections::BTreeMap::new();
        };
        let mut targets: std::collections::BTreeMap<_, _> = state
            .targets
            .iter()
            .filter(|entry| {
                entry
                    .state
                    .as_option()
                    .is_some_and(|state| state.kind.as_known() == Some(v1::ConnectorTargetKind::Thread))
            })
            .filter_map(|entry| {
                let target = entry.target.as_option()?.clone();
                Some((target.clone(), target))
            })
            .collect();
        targets.extend(
            state
                .external
                .iter()
                .filter_map(|entry| Some((entry.target.as_option()?.clone(), entry.external.as_option()?.clone()))),
        );
        targets
    }

    pub fn copies(
        &self,
        owner: &trogonai_board_proto::v1::PrincipalId,
        message: &str,
    ) -> std::collections::BTreeMap<v1::ConnectorTarget, (v1::ConnectorCopy, v1::ConnectorFiles)> {
        self.owners
            .iter()
            .find(|saved| saved.owner.as_option() == Some(owner))
            .and_then(|state| state.messages.iter().find(|saved| saved.message_id == message))
            .map(|state| {
                state
                    .copies
                    .iter()
                    .filter_map(|entry| {
                        let copy = entry.state.as_option()?.external.as_option()?.clone();
                        let files = entry.state.as_option()?.files.as_option()?.clone();
                        Some((entry.target.as_option()?.clone(), (copy, files)))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn files(
        &self,
        owner: &trogonai_board_proto::v1::PrincipalId,
        message: &str,
        target: &v1::ConnectorTarget,
    ) -> Option<&v1::ConnectorFiles> {
        self.owners
            .iter()
            .find(|saved| saved.owner.as_option() == Some(owner))?
            .messages
            .iter()
            .find(|saved| saved.message_id == message)?
            .copies
            .iter()
            .find(|entry| entry.target.as_option() == Some(target))?
            .state
            .as_option()?
            .files
            .as_option()
    }

    pub fn failures(
        &self,
        owner: &trogonai_board_proto::v1::PrincipalId,
        message: &str,
    ) -> std::collections::BTreeMap<v1::ConnectorTarget, String> {
        self.owners
            .iter()
            .find(|saved| saved.owner.as_option() == Some(owner))
            .and_then(|state| state.messages.iter().find(|saved| saved.message_id == message))
            .map(|state| {
                state
                    .copies
                    .iter()
                    .filter_map(|entry| {
                        Some((
                            entry.target.as_option()?.clone(),
                            entry.state.as_option()?.error.clone()?,
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
}

static DEFAULT_PRINCIPAL: trogonai_board_proto::v1::PrincipalId =
    trogonai_board_proto::v1::PrincipalId { value: String::new() };

impl v1::Message {
    pub fn mentioned_profiles(&self) -> Vec<(&String, &v1::ConnectorActor)> {
        let mut actors: Vec<_> = self
            .mentioned_actors
            .as_option()
            .map_or(&[][..], |mentioned| &mentioned.entries)
            .iter()
            .filter_map(|entry| entry.actor.as_option().map(|actor| (&entry.handle, actor)))
            .collect();
        if let Some(metadata) = self.sync_import.as_option()
            && let Some(mentioned) = metadata.mentioned.as_option()
        {
            actors.extend(mentioned.iter().filter(|(actor, _)| {
                !self
                    .mentioned_actors
                    .as_option()
                    .is_some_and(|saved| saved.contains_key(actor))
            }));
        }
        actors
    }

    pub fn connector_links(&self) -> &[v1::ConnectorLink] {
        if self.links.is_empty() {
            self.sync_import.as_option().map_or(&[], |metadata| &metadata.links)
        } else {
            &self.links
        }
    }
}
