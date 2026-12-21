use std::collections::BTreeMap;

use anyhow::anyhow;
use board_domain::board::ChannelPath;
use board_domain::thread::{ConnectorLink, ConnectorOrigin, Message, ThreadError, ThreadState};
use trogon_decider_runtime::StreamPosition;

use super::constants::CONNECTOR_KEY;
use super::types::{
    GitHubChange, GitHubChangeAction, GitHubCommand, GitHubImport, GitHubLink, GitHubTarget, GitHubVersion,
    labels_from_map,
};
use crate::connector_change::{ConnectorChangeInput, ConnectorMutationInput, ConnectorTargetInput};
use crate::connector_identity::root_id;
use crate::connector_import::ConnectorPostInput;
use crate::gateway_ingress::{GatewayCommandContext, GatewayCommandError, GatewayCommandExecutor};

#[derive(Clone, Copy, Debug, Default)]
pub struct GitHubCommandExecutor;

impl GitHubCommandExecutor {
    fn thread_id(
        &self,
        external_thread: &str,
        context: &GatewayCommandContext<'_>,
    ) -> Result<String, GatewayCommandError> {
        root_id(context.board, context.caller, external_thread).map_err(GatewayCommandError::retry)
    }

    async fn state(
        &self,
        thread: &str,
        context: &GatewayCommandContext<'_>,
    ) -> Result<ThreadState, GatewayCommandError> {
        context
            .store
            .thread_state(context.board, thread)
            .await
            .map_err(GatewayCommandError::retry)
    }

    fn message<'a>(&self, state: &'a ThreadState, target: &GitHubTarget) -> Option<&'a Message> {
        match target {
            GitHubTarget::Root => state.root(),
            GitHubTarget::Reply { message } => state.messages().find(|candidate| {
                candidate
                    .sync_import
                    .as_option()
                    .and_then(|metadata| metadata.origin.as_option())
                    .is_some_and(|origin| origin.message == *message)
            }),
        }
    }

    /// The links as Board stores them, naming the Board message for each
    /// linked item already imported from the same repository.
    async fn resolve_links(
        &self,
        links: Vec<GitHubLink>,
        context: &GatewayCommandContext<'_>,
    ) -> Result<Vec<ConnectorLink>, GatewayCommandError> {
        let mut resolved = Vec::with_capacity(links.len());
        for link in links {
            let mut message = None;
            if let Some(target) = &link.target {
                for external_thread in &target.threads {
                    let thread = self.thread_id(external_thread, context)?;
                    let state = self.state(&thread, context).await?;
                    if let Some(found) = self.message(&state, &target.message) {
                        message = Some(found.id.clone());
                        break;
                    }
                }
            }
            resolved.push(ConnectorLink {
                url: link.url,
                message,
                snapshot: Default::default(),
                unavailable: None,
            });
        }
        Ok(resolved)
    }

    fn version(&self, message: &Message) -> Option<GitHubVersion> {
        let origin = message
            .sync_import
            .as_option()
            .and_then(|metadata| metadata.origin.as_option())?;
        GitHubVersion::from_context(origin.context.as_deref())
    }

    fn version_allows(&self, current: Option<&GitHubVersion>, incoming: &GitHubVersion, head_change: bool) -> bool {
        let Some(current) = current else {
            return true;
        };
        if incoming.updated_at < current.updated_at {
            return false;
        }
        if head_change && incoming.head_sha == current.head_sha {
            return false;
        }
        true
    }

    fn version_context(&self, version: &GitHubVersion) -> Result<String, GatewayCommandError> {
        version
            .context()
            .map_err(|error| GatewayCommandError::poison(anyhow!(error)))
    }

    fn origin(&self, import: &GitHubImport) -> Result<ConnectorOrigin, GatewayCommandError> {
        Ok(ConnectorOrigin {
            channel: Some(import.external_channel.clone()),
            thread: import.thread.clone(),
            message: import.message.clone(),
            subthread: None,
            context: Some(self.version_context(&import.version)?),
        })
    }

    async fn import_root(
        &self,
        import: GitHubImport,
        context: &GatewayCommandContext<'_>,
    ) -> Result<(), GatewayCommandError> {
        let thread = self.thread_id(&import.thread, context)?;
        let state = self.state(&thread, context).await?;
        if state.root().is_some() {
            return Err(GatewayCommandError::AlreadyApplied);
        }
        let admission = context
            .store
            .admit_connector_source(
                context.board,
                context.caller,
                CONNECTOR_KEY,
                &import.external_channel,
                &import.thread,
            )
            .await
            .map_err(Self::map_error)?;
        let channel = admission.channel().clone();
        let author = import.actor.handle();
        let origin = self.origin(&import)?;
        let links = self.resolve_links(import.links, context).await?;
        let input = ConnectorPostInput {
            channel: &channel,
            key: CONNECTOR_KEY,
            from: Some(CONNECTOR_KEY),
            id: Some(&import.message),
            author: &author,
            display: import.actor.connector_actor(),
            content: import.content,
            labels: labels_from_map(&import.labels),
            no_sync: true,
            origin: Some(origin),
            mentioned: BTreeMap::new(),
            attachments: Vec::new(),
            links,
            reply_to: None,
            after: None,
        };
        match context
            .store
            .import_connector_root_with_command_id(context.board, context.caller, input, Vec::new(), context.command_id)
            .await
        {
            Ok(_) => Ok(()),
            Err(error) => Err(Self::map_error(error)),
        }
    }

    async fn import_reply(
        &self,
        import: GitHubImport,
        context: &GatewayCommandContext<'_>,
    ) -> Result<(), GatewayCommandError> {
        let thread = self.thread_id(&import.thread, context)?;
        let state = self.state(&thread, context).await?;
        let Some(root) = state.root() else {
            return Err(GatewayCommandError::retry(anyhow!(
                "GitHub reply target has not been imported"
            )));
        };
        if root.is_deleted() {
            return Err(GatewayCommandError::AlreadyApplied);
        }
        let channel: ChannelPath = state
            .channel
            .as_deref()
            .ok_or_else(|| GatewayCommandError::retry(anyhow!("GitHub reply thread has no channel")))?
            .parse()
            .map_err(GatewayCommandError::retry)?;
        if self
            .message(
                &state,
                &GitHubTarget::Reply {
                    message: import.message.clone(),
                },
            )
            .is_some()
        {
            return Err(GatewayCommandError::AlreadyApplied);
        }
        let author = import.actor.handle();
        let origin = self.origin(&import)?;
        let links = self.resolve_links(import.links, context).await?;
        let input = ConnectorPostInput {
            channel: &channel,
            key: CONNECTOR_KEY,
            from: Some(CONNECTOR_KEY),
            id: Some(&import.message),
            author: &author,
            display: import.actor.connector_actor(),
            content: import.content,
            labels: labels_from_map(&import.labels),
            no_sync: true,
            origin: Some(origin),
            mentioned: BTreeMap::new(),
            attachments: Vec::new(),
            links,
            reply_to: None,
            after: None,
        };
        match context
            .store
            .import_connector_reply_with_command_id(
                context.board,
                context.caller,
                &thread,
                input,
                Vec::new(),
                context.command_id,
            )
            .await
        {
            Ok(_) => Ok(()),
            Err(error) => Err(Self::map_error(error)),
        }
    }

    async fn change(
        &self,
        change: GitHubChange,
        context: &GatewayCommandContext<'_>,
    ) -> Result<(), GatewayCommandError> {
        let thread = self.thread_id(&change.thread, context)?;
        let observed = context
            .store
            .observe_thread(context.board, &thread)
            .await
            .map_err(GatewayCommandError::retry)?;
        let expected_position = observed.position;
        let state = observed.state;
        let Some(message) = self.message(&state, &change.target) else {
            return Err(GatewayCommandError::retry(anyhow!(
                "GitHub change target has not been imported"
            )));
        };
        if message.is_deleted() {
            return Err(GatewayCommandError::AlreadyApplied);
        }
        let current_version = self.version(message);
        let head_change = matches!(&change.action, GitHubChangeAction::Labels { head_change: true, .. });
        if !self.version_allows(current_version.as_ref(), &change.version, head_change) {
            return Err(GatewayCommandError::AlreadyApplied);
        }
        let update_version = current_version.as_ref() != Some(&change.version);
        match &change.action {
            GitHubChangeAction::Edit { content } => {
                let content = content.clone();
                if message.content.as_option() == Some(&content) {
                    if update_version {
                        return self.touch(change, context, expected_position).await;
                    }
                    return Err(GatewayCommandError::AlreadyApplied);
                }
                self.write(
                    change,
                    ConnectorMutationInput::Edit {
                        content: content.clone(),
                        revision: None,
                        mentioned: BTreeMap::new(),
                    },
                    context,
                    expected_position,
                )
                .await
            }
            GitHubChangeAction::Labels { labels, .. } => {
                let labels = labels.clone();
                let current = self.labels(message);
                let changes = self.label_changes(&current, &labels);
                if changes.is_empty() {
                    if update_version {
                        return self.touch(change, context, expected_position).await;
                    }
                    return Err(GatewayCommandError::AlreadyApplied);
                }
                let expected = changes
                    .keys()
                    .map(|key| (key.clone(), current.get(key).cloned()))
                    .collect();
                self.write(
                    change,
                    ConnectorMutationInput::Labels { changes, expected },
                    context,
                    expected_position,
                )
                .await
            }
            GitHubChangeAction::Links { links } => {
                let links = self.resolve_links(links.clone(), context).await?;
                if message.connector_links() == links.as_slice() {
                    if update_version {
                        return self.touch(change, context, expected_position).await;
                    }
                    return Err(GatewayCommandError::AlreadyApplied);
                }
                self.write(
                    change,
                    ConnectorMutationInput::Links { links },
                    context,
                    expected_position,
                )
                .await
            }
            GitHubChangeAction::Delete => {
                self.write(
                    change,
                    ConnectorMutationInput::Delete { revision: None },
                    context,
                    expected_position,
                )
                .await
            }
        }
    }

    fn labels(&self, message: &Message) -> BTreeMap<String, String> {
        message
            .labels
            .as_option()
            .map(|labels| {
                labels
                    .into_iter()
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn label_changes(
        &self,
        current: &BTreeMap<String, String>,
        desired: &BTreeMap<String, String>,
    ) -> BTreeMap<String, Option<String>> {
        let mut changes = BTreeMap::new();
        for (key, value) in desired {
            if current.get(key) != Some(value) {
                changes.insert(key.clone(), Some(value.clone()));
            }
        }
        for key in current.keys() {
            if !desired.contains_key(key) {
                changes.insert(key.clone(), None);
            }
        }
        changes
    }

    async fn touch(
        &self,
        change: GitHubChange,
        context: &GatewayCommandContext<'_>,
        expected_position: Option<StreamPosition>,
    ) -> Result<(), GatewayCommandError> {
        self.write(
            change,
            ConnectorMutationInput::Labels {
                changes: BTreeMap::new(),
                expected: BTreeMap::new(),
            },
            context,
            expected_position,
        )
        .await
    }

    async fn write(
        &self,
        change: GitHubChange,
        mutation: ConnectorMutationInput,
        context: &GatewayCommandContext<'_>,
        expected_position: Option<StreamPosition>,
    ) -> Result<(), GatewayCommandError> {
        let author = change.actor.handle();
        let source_context = self.version_context(&change.version)?;
        let target = match &change.target {
            GitHubTarget::Root => ConnectorTargetInput::RootOrigin(&change.thread),
            GitHubTarget::Reply { message } => ConnectorTargetInput::Origin {
                thread: &change.thread,
                message,
            },
        };
        let input = ConnectorChangeInput {
            key: CONNECTOR_KEY,
            from: Some(CONNECTOR_KEY),
            author: &author,
            display: change.actor.connector_actor(),
            target,
            change: mutation,
            source_context: Some(source_context),
        };
        match context
            .store
            .change_connector_message_with_command_id(
                context.board,
                context.caller,
                input,
                context.command_id,
                expected_position,
            )
            .await
        {
            Ok(Some(_)) => Ok(()),
            Ok(None) => Err(GatewayCommandError::retry(anyhow!("GitHub change target disappeared"))),
            Err(error) => Err(Self::map_error(error)),
        }
    }

    fn map_error(error: anyhow::Error) -> GatewayCommandError {
        let duplicate = crate::gateway_ingress::is_duplicate_event_id(&error)
            || error.chain().any(|cause| {
                matches!(
                    cause.downcast_ref::<ThreadError>(),
                    Some(
                        ThreadError::AlreadyApplied { .. }
                            | ThreadError::NoChange
                            | ThreadError::MessageExists
                            | ThreadError::ThreadExists
                    )
                )
            });
        if duplicate {
            GatewayCommandError::AlreadyApplied
        } else {
            GatewayCommandError::retry(error)
        }
    }
}

fn automation_error(error: anyhow::Error) -> GatewayCommandError {
    if error
        .chain()
        .any(|cause| cause.is::<crate::github_automation::GitHubAutomationError>())
    {
        GatewayCommandError::poison(error)
    } else {
        GatewayCommandError::retry(error)
    }
}

#[async_trait::async_trait]
impl GatewayCommandExecutor<GitHubCommand> for GitHubCommandExecutor {
    async fn execute(
        &self,
        command: GitHubCommand,
        context: GatewayCommandContext<'_>,
    ) -> Result<(), GatewayCommandError> {
        match command {
            GitHubCommand::ImportRoot(import) => self.import_root(import, &context).await,
            GitHubCommand::ImportReply(import) => self.import_reply(import, &context).await,
            GitHubCommand::Change(change) => self.change(change, &context).await,
            GitHubCommand::Automation(inbound) => context
                .store
                .ingest_github_automation(&context, inbound)
                .await
                .map_err(automation_error),
        }
    }
}
