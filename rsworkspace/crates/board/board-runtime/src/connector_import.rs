use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, ensure};
use board_domain::{
    board::ChannelPath,
    thread::{
        ConnectorActor, ConnectorImportMetadata, ConnectorLink, ConnectorOrigin, Content, Labels, ThreadAction,
        ThreadCommand, ThreadError, ThreadState, ThreadWrite, mentioned_handles,
    },
};

use crate::{
    Store,
    access::{AccessError, Caller, WriteReceipt},
    attachment_claims::AttachmentClaims,
    attachments::{ATTACHMENTS_PER_MESSAGE_LIMIT, valid_attachment_id},
    connector_admission::ConnectorIntake,
    connector_write::ConnectorWriteIds,
    constants::{self, MAX_PROVIDER_FILE_MEDIA_TYPE, MAX_PROVIDER_FILE_NAME, MAX_PROVIDER_FILE_URL},
};
use trogon_decider_runtime::CommandId;
use trogonai_board_threads_proto::threads::v1::{
    __buffa::oneof::attachment::Source, Attachment, AttachmentAvailability,
};
use trogonai_identity_proto::trogonai::files::types::v1alpha1::__buffa::oneof::provider_file_ref::Kind;

pub struct ConnectorPostInput<'a> {
    pub channel: &'a ChannelPath,
    pub key: &'a str,
    pub from: Option<&'a str>,
    pub id: Option<&'a str>,
    pub author: &'a str,
    pub display: ConnectorActor,
    pub content: Content,
    pub labels: Labels,
    pub no_sync: bool,
    pub origin: Option<ConnectorOrigin>,
    pub mentioned: BTreeMap<String, ConnectorActor>,
    pub attachments: Vec<String>,
    pub links: Vec<ConnectorLink>,
    pub reply_to: Option<&'a str>,
    pub after: Option<&'a str>,
}

fn bounded(value: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&value.encode_utf16().count()) && !value.contains('\0')
}

/// An absolute HTTPS URL with a host and no credentials, as written: the URL
/// parser would otherwise repair forms such as `https:///path` into a host.
pub(crate) fn https_url(value: &str) -> bool {
    bounded(value, 1, MAX_PROVIDER_FILE_URL)
        && value
            .strip_prefix("https://")
            .is_some_and(|rest| !rest.starts_with(['/', '\\']))
        && !value.chars().any(|c| c.is_whitespace() || c.is_control())
        && reqwest::Url::parse(value).is_ok_and(|url| {
            url.scheme() == "https" && url.host_str().is_some() && url.username().is_empty() && url.password().is_none()
        })
}

/// A provider file fits what Board stores: a pending attachment with an upload-shaped id, named and sized the
/// way the source event declared it, naming the file by the provider's own ids, located (when at all) by an
/// HTTPS URL, and bound to no connection, which a gateway delivery does not name.
pub(crate) fn valid_provider_attachment(attachment: &Attachment) -> bool {
    let Some(Source::Provider(source)) = &attachment.source else {
        return false;
    };
    let names_file = match &source.r#ref.kind {
        Some(Kind::SlackFile(file)) => bounded(&file.team_id, 1, 128) && bounded(&file.file_id, 1, 128),
        Some(Kind::GithubReleaseAsset(asset)) => {
            asset.installation_id > 0
                && asset.repository_id > 0
                && asset.asset_id > 0
                && bounded(&asset.owner, 1, 128)
                && bounded(&asset.repo, 1, 128)
        }
        None => false,
    };
    names_file
        && valid_attachment_id(&attachment.id)
        && bounded(&attachment.name, 1, MAX_PROVIDER_FILE_NAME)
        && bounded(&attachment.content_type, 1, MAX_PROVIDER_FILE_MEDIA_TYPE)
        && attachment.availability == Some(AttachmentAvailability::ATTACHMENT_AVAILABILITY_PENDING.into())
        && source.declared.file_name == attachment.name
        && source.declared.declared_size.unwrap_or_default() == attachment.size
        && source
            .declared
            .media_type
            .as_deref()
            .is_none_or(|media| bounded(media, 1, MAX_PROVIDER_FILE_MEDIA_TYPE))
        && !source.connection.is_set()
        && source
            .location
            .as_option()
            .is_none_or(|location| https_url(&location.download_url))
}

/// The byte length of the longest prefix of `value` that fits in `max` UTF-16 code units.
pub(crate) fn utf16_prefix_end(value: &str, max: usize) -> usize {
    let mut units = 0;
    for (at, ch) in value.char_indices() {
        units += ch.len_utf16();
        if units > max {
            return at;
        }
    }
    value.len()
}

pub(crate) fn post_key(id: &str) -> String {
    format!("board.connector.import:{id}")
}

pub(crate) use crate::connector_authorization::validate_origin_for_import;

pub(crate) fn rewrite_mentions(
    caller: &Caller,
    key: &str,
    markdown: &str,
    candidates: BTreeMap<String, ConnectorActor>,
) -> Result<(String, BTreeMap<String, ConnectorActor>)> {
    let mentioned = mentioned_handles(markdown);
    let namespace = format!("{key}:");
    let mut actors = BTreeMap::new();
    let ids: BTreeMap<_, _> = mentioned
        .iter()
        .filter(|id| id.strip_prefix(&namespace).is_some_and(|tail| !tail.is_empty()))
        .map(|id| {
            (
                id.clone(),
                Caller {
                    profile: Some(id.clone()),
                    ..caller.clone()
                }
                .actor(),
            )
        })
        .collect();
    for (id, profile) in candidates.into_iter().filter(|(id, _)| mentioned.contains(id)) {
        ensure!(
            id.strip_prefix(&namespace).is_some_and(|tail| !tail.is_empty()),
            AccessError::Denied
        );
        let actor = Caller {
            profile: Some(id.clone()),
            ..caller.clone()
        }
        .actor();
        actors.insert(actor, profile);
    }
    let mut output = String::with_capacity(markdown.len());
    let mut tokens = Vec::new();
    let mut copied = 0;
    for (at, _) in markdown.match_indices("@[") {
        if at < copied {
            continue;
        }
        if markdown[..at]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '@' | '\\'))
        {
            continue;
        }
        let Some((id, _)) = markdown[at + 2..].split_once(']') else {
            continue;
        };
        let Some(actor) = ids.get(id) else {
            continue;
        };
        output.push_str(&markdown[copied..at]);
        let start = output.len();
        output.push_str("@[");
        output.push_str(actor);
        output.push(']');
        tokens.push(start..output.len());
        copied = at + id.len() + 3;
    }
    output.push_str(&markdown[copied..]);
    // Expanding a mention lengthens the text, so cut it back to the limit, never inside a mention, and drop
    // the actors whose mention the cut removed.
    let mut end = utf16_prefix_end(&output, constants::MAX_MARKDOWN);
    if end < output.len() {
        if let Some(token) = tokens.iter().find(|token| token.start < end && end < token.end) {
            end = token.start;
        }
        output.truncate(end);
        // An escaped `\@[...]` stays literal text, so only a live mention keeps its actor.
        let kept = mentioned_handles(&output);
        actors.retain(|actor, _| kept.contains(actor));
    }
    Ok((output, actors))
}

impl Store {
    pub async fn import_connector_root(
        &self,
        board: &str,
        caller: &Caller,
        input: ConnectorPostInput<'_>,
    ) -> Result<WriteReceipt> {
        Box::pin(self.post_connector(board, caller, None, input, None, ConnectorWriteIds::default())).await
    }

    /// Imports a root under the gateway's command id, keeping `files` as pending provider attachments.
    pub async fn import_connector_root_with_command_id(
        &self,
        board: &str,
        caller: &Caller,
        input: ConnectorPostInput<'_>,
        files: Vec<Attachment>,
        command_id: CommandId,
    ) -> Result<WriteReceipt> {
        Box::pin(self.post_connector_with_files(
            board,
            caller,
            None,
            input,
            files,
            ConnectorWriteIds {
                command_id: Some(command_id),
            },
        ))
        .await
    }

    pub async fn import_connector_reply(
        &self,
        board: &str,
        caller: &Caller,
        thread: &str,
        input: ConnectorPostInput<'_>,
    ) -> Result<WriteReceipt> {
        Box::pin(self.post_connector(board, caller, Some(thread), input, None, ConnectorWriteIds::default())).await
    }

    /// Imports a reply under the gateway's command id, keeping `files` as pending provider attachments.
    pub async fn import_connector_reply_with_command_id(
        &self,
        board: &str,
        caller: &Caller,
        thread: &str,
        input: ConnectorPostInput<'_>,
        files: Vec<Attachment>,
        command_id: CommandId,
    ) -> Result<WriteReceipt> {
        Box::pin(self.post_connector_with_files(
            board,
            caller,
            Some(thread),
            input,
            files,
            ConnectorWriteIds {
                command_id: Some(command_id),
            },
        ))
        .await
    }

    async fn post_connector_with_files(
        &self,
        board: &str,
        caller: &Caller,
        reply: Option<&str>,
        input: ConnectorPostInput<'_>,
        files: Vec<Attachment>,
        ids: ConnectorWriteIds,
    ) -> Result<WriteReceipt> {
        Box::pin(self.post_connector_scoped(board, caller, reply, input, files, None, ids)).await
    }

    pub(crate) async fn post_connector(
        &self,
        board: &str,
        caller: &Caller,
        reply: Option<&str>,
        input: ConnectorPostInput<'_>,
        intake: Option<&ConnectorIntake>,
        ids: ConnectorWriteIds,
    ) -> Result<WriteReceipt> {
        Box::pin(self.post_connector_scoped(board, caller, reply, input, Vec::new(), intake, ids)).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn post_connector_scoped(
        &self,
        board: &str,
        caller: &Caller,
        reply: Option<&str>,
        input: ConnectorPostInput<'_>,
        files: Vec<Attachment>,
        intake: Option<&ConnectorIntake>,
        ids: ConnectorWriteIds,
    ) -> Result<WriteReceipt> {
        if let Some(intake) = intake {
            self.refresh_connector_intake(board, caller, intake).await?;
        }
        let key = self
            .authorize_connector(board, caller, input.channel, input.key)
            .await?;
        let namespace = format!("{}:", key.as_str());
        ensure!(
            input
                .author
                .strip_prefix(&namespace)
                .is_some_and(|tail| !tail.is_empty())
                && !input.author.contains('\0')
                && input.from.is_none_or(|from| from == key.as_str()),
            AccessError::Denied
        );
        ensure!(
            input
                .id
                .is_none_or(|id| (1..=200).contains(&id.encode_utf16().count()) && !id.contains('\0'))
                && input.content.markdown.encode_utf16().count() <= 10000
                && input.links.len() <= 10
                && input.mentioned.len() <= 50
                && input.content.attachments.is_empty()
                && input.attachments.len() + files.len() <= ATTACHMENTS_PER_MESSAGE_LIMIT
                && files.iter().all(valid_provider_attachment)
                && files.iter().map(|file| &file.id).collect::<BTreeSet<_>>().len() == files.len(),
            crate::InvalidRequest("invalid connector import")
        );
        if let Some(origin) = &input.origin {
            validate_origin_for_import(origin, &key, input.from)?;
            ensure!(
                origin
                    .thread()
                    .strip_prefix(&namespace)
                    .is_some_and(|tail| !tail.is_empty())
                    && origin
                        .channel()
                        .is_none_or(|channel| channel.strip_prefix(&namespace).is_some_and(|tail| !tail.is_empty())),
                AccessError::Denied
            );
        }
        ensure!(
            reply.is_some() || (input.after.is_none() && input.reply_to.is_none()),
            crate::InvalidRequest("a root has no reply precondition")
        );
        let profiled = Caller {
            profile: Some(input.author.into()),
            profile_details: Some(input.display.profile().clone()),
            ..caller.clone()
        };
        let actor = profiled.actor();
        let owner = caller.actor();
        let receipt_key = input.id.map(post_key);
        if let Some(receipt_key) = &receipt_key
            && let Some((history, message)) = self.read_bound_post(board, &profiled, &owner, receipt_key).await?
        {
            let landed = history.state.message(&message).ok_or(ThreadError::KeyConflict)?;
            let stored = landed.sync_import.as_option().ok_or(ThreadError::KeyConflict)?;
            let placement = match reply {
                None => history.state.thread_id.as_deref() == Some(message.as_str()),
                Some(thread) => {
                    history.state.thread_id.as_deref() == Some(thread)
                        && message != thread
                        && landed.reply_to.as_deref() == input.reply_to
                }
            };
            ensure!(
                stored
                    .key
                    .as_option()
                    .is_some_and(|stored| stored.value == key.as_str())
                    && history.state.channel.as_deref() == Some(input.channel.as_str())
                    && placement,
                ThreadError::KeyConflict
            );
            if let Some(intake) = intake {
                self.refresh_connector_intake(board, caller, intake).await?;
            }
            return self
                .original_receipt(
                    board,
                    history.state.thread_id.as_deref().context(ThreadError::NoThread)?,
                    &actor,
                    receipt_key,
                )
                .await;
        }
        let thread = match reply {
            Some(thread) => {
                crate::thread_id(thread)?;
                thread.to_owned()
            }
            None => input
                .origin
                .as_ref()
                .map(|origin| crate::connector_identity::root_id(caller, origin.thread()))
                .transpose()?
                .unwrap_or_default(),
        };
        let current = if thread.is_empty() {
            ThreadState::default()
        } else {
            self.thread_state(board, &thread).await?
        };
        if reply.is_none() {
            ensure!(
                current.thread_id.is_none()
                    && (thread.is_empty() || !self.has_issue_reservation(board, &thread).await?),
                ThreadError::ThreadExists
            );
        } else {
            let root = current
                .root()
                .filter(|root| !root.is_deleted())
                .ok_or(ThreadError::NoThread)?;
            ensure!(
                current.channel.as_deref() == Some(input.channel.as_str()),
                AccessError::Denied
            );
            ensure!(!current.conversation().locked, ThreadError::Locked);
            if let Some(origin) = &input.origin {
                let claimed = self
                    .connector_claimed_thread(board, caller, key.as_str(), origin.thread())
                    .await?;
                let own_import = caller.authored_message(&root.author)
                    && (root.sync_import.as_option().is_some_and(|metadata| {
                        metadata
                            .key
                            .as_option()
                            .is_some_and(|stored| stored.value == key.as_str())
                            && metadata.origin.as_option().is_some_and(|linked| {
                                linked.thread() == origin.thread() || linked.subthread() == Some(origin.thread())
                            })
                    }) || root.slack_origin.as_option().is_some_and(|metadata| {
                        metadata.key == key.as_str() && metadata.origin.thread == origin.thread()
                    }));
                ensure!(
                    claimed.as_deref() == Some(thread.as_str()) || (claimed.is_none() && own_import),
                    AccessError::Denied
                );
            }
        }
        // Without a receipt id, the reply id comes from the external message it copies, so a retry of
        // one logical import is the same reservation owner as the attempt it repeats.
        let reply_id = match (&receipt_key, reply, &input.origin) {
            (None, Some(_), Some(origin)) => crate::connector_identity::imported_reply_id(
                caller,
                &thread,
                origin.subthread().unwrap_or(origin.thread()),
                origin.message(),
            )?,
            _ => String::new(),
        };
        let mut content = input.content;
        let (markdown, mentioned) = rewrite_mentions(caller, key.as_str(), &content.markdown, input.mentioned)?;
        content.markdown = markdown;
        content.attachments = self
            .attachments_for_message(
                board,
                caller,
                input.channel,
                &AttachmentClaims {
                    ids: input.attachments,
                    same_channel_only: false,
                },
            )
            .await?;
        content.attachments.extend(files);
        let generated_key = || trogonai_board_threads_proto::threads::v1::ConnectorKey {
            value: key.as_str().to_owned(),
        };
        let mut mentioned_actors = trogonai_board_threads_proto::threads::v1::MentionedActors::default();
        mentioned_actors.extend(mentioned);
        let metadata = ConnectorImportMetadata {
            key: generated_key().into(),
            from: match input.from {
                Some(_) => generated_key().into(),
                None => Default::default(),
            },
            origin: match input.origin {
                Some(origin) => origin.into(),
                None => Default::default(),
            },
            author: input.display.into(),
            mentioned: mentioned_actors.into(),
            links: input.links,
        };
        let action = if reply.is_some() {
            ThreadAction::ImportConnectorReply {
                id: reply_id,
                content,
                labels: input.labels,
                metadata,
                no_sync: input.no_sync,
                after: input.after.map(str::to_owned),
                reply_to: input.reply_to.map(str::to_owned),
            }
        } else {
            ThreadAction::ImportConnectorRoot {
                channel: input.channel.as_str().into(),
                content,
                labels: input.labels,
                metadata,
                no_sync: input.no_sync,
            }
        };
        let command = ThreadCommand {
            can_write_locked: false,
            actor_is_workload: true,
            actor_profile: profiled.actor_profile(),
            thread_id: thread,
            actor,
            idempotency_key: receipt_key,
            action,
        };
        let command = self
            .bind_request_for_owner(board, command, &current, Some(&owner))
            .await?;
        #[cfg(feature = "test-support")]
        if let ThreadAction::ImportConnectorReply { id, .. } = &command.action {
            crate::issues::transfers::test_hook::connector_bound(id).await?;
        }
        self.authorize_connector(board, caller, input.channel, key.as_str())
            .await?;
        let result = if reply.is_some() {
            Box::pin(crate::lookup::Lookups::connector_reply(
                self, board, caller, &command, intake, ids,
            ))
            .await
        } else if let Some(intake) = intake {
            Box::pin(self.append_connector_import_scoped(board, caller, &command, None, Some(intake), ids)).await
        } else if ids.command_id.is_none() {
            Box::pin(self.append_connector_import(board, caller, &command, None)).await
        } else {
            Box::pin(self.append_connector_import_with_ids(board, caller, &command, None, ids)).await
        };
        match result {
            Ok(result) => Ok(WriteReceipt::from_event(
                board,
                result
                    .events
                    .as_slice()
                    .last()
                    .context("connector import has no event")?,
                result.stream_position.as_u64(),
            )),
            Err(error) => {
                if let Some(receipt_key) = &command.idempotency_key
                    && let Err(ThreadError::AlreadyApplied { .. }) = self
                        .thread_state(board, &command.thread_id)
                        .await?
                        .decide(&ThreadWrite::new(&command, self.live_run_details)?)
                {
                    self.authorize_connector(board, caller, input.channel, key.as_str())
                        .await?;
                    if let Some(intake) = intake {
                        self.verify_connector_intake_command(board, caller, intake, &command)
                            .await?;
                    }
                    return self
                        .original_receipt(board, &command.thread_id, &command.actor, receipt_key)
                        .await;
                }
                Err(error)
            }
        }
    }
}

#[cfg(test)]
mod mentions_tests;
#[cfg(test)]
mod tests;
