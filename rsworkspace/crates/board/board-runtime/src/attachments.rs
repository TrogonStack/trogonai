mod direct;

pub use direct::{DIRECT_ATTACHMENT_LIMIT, DirectUpload, DirectUploadError, UploadAdmission};

use std::{collections::BTreeSet, io::Cursor, sync::LazyLock};

use anyhow::{Context, Result, anyhow, ensure};
use async_nats::jetstream::object_store::{
    Config, GetErrorKind, InfoErrorKind, Object, ObjectInfo, ObjectMetadata, ObjectStore,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use board_domain::{
    board::{ChannelPath, ChannelPattern, GrantScope, Permission, Principal},
    thread::ThreadError,
};

pub use board_domain::thread::Attachment;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;
use trogonai_proto::board::threads::v1::__buffa::oneof::attachment::Source;
use trogonai_proto::board::v1::__buffa::oneof::principal::Kind;

use crate::{
    Store,
    access::{AccessError, Caller},
    board_id,
};

pub(crate) mod constants;
use constants::BLOB_BUCKET;
pub use constants::{ATTACHMENT_LIMIT, ATTACHMENTS_PER_MESSAGE_LIMIT};

pub use crate::attachment_claims::AttachmentClaims;

#[cfg(test)]
mod tests;

#[derive(Debug, thiserror::Error)]
pub enum AttachmentError {
    #[error("attachment not found")]
    Missing,
    #[error("the file is empty")]
    Empty,
    #[error("attachments are at most 4 MB")]
    TooLarge,
    #[error("attachment names can't start with a dot")]
    DotFile,
    #[error("attachment names can't hold invisible formatting characters")]
    InvisibleName,
}

fn principal_to_proto(value: &Principal) -> trogonai_proto::board::v1::Principal {
    let principal_id = |id: &board_domain::board::PrincipalId| trogonai_proto::board::v1::PrincipalId {
        value: id.as_str().to_owned(),
    };
    let kind = match value {
        Principal::Person(id) => Kind::Person(Box::new(principal_id(id))),
        Principal::Workload(id) => Kind::Workload(Box::new(principal_id(id))),
    };
    trogonai_proto::board::v1::Principal { kind: Some(kind) }
}

fn principal_from_proto(value: &trogonai_proto::board::v1::Principal) -> Option<Principal> {
    let id =
        |id: &trogonai_proto::board::v1::PrincipalId| board_domain::board::PrincipalId::try_from(id.value.clone()).ok();
    match value.kind.as_ref()? {
        Kind::Person(value) => id(value).map(Principal::Person),
        Kind::Workload(value) => id(value).map(Principal::Workload),
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct StoredAttachment {
    attachment: Attachment,
    uploader: Principal,
}

impl StoredAttachment {
    fn new(mut attachment: Attachment, uploader: Principal) -> Self {
        attachment.uploader = principal_to_proto(&uploader).into();
        Self { attachment, uploader }
    }

    fn into_attachment(mut self) -> Attachment {
        self.attachment.uploader = principal_to_proto(&self.uploader).into();
        self.attachment
    }
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum StoredAttachmentRecord {
    Wrapped(StoredAttachment),
    Bare(Attachment),
}

impl Store {
    async fn attachment_blobs(&self) -> Result<&ObjectStore> {
        self.attachment_blobs
            .get_or_try_init(|| async {
                Ok(self
                    .js
                    .create_object_store(Config {
                        bucket: BLOB_BUCKET.into(),
                        ..Default::default()
                    })
                    .await?)
            })
            .await
    }

    pub async fn upload_attachment(
        &self,
        board: &str,
        caller: &Caller,
        name: Option<&str>,
        content_type: Option<&str>,
        bytes: &[u8],
    ) -> Result<Attachment> {
        self.authorize_attachment_upload(board, caller).await?;
        ensure!(!bytes.is_empty(), AttachmentError::Empty);
        ensure!(bytes.len() <= ATTACHMENT_LIMIT, AttachmentError::TooLarge);
        let name = attachment_name(name)?;
        let content_type = media_type(content_type);
        let store = self.attachment_blobs().await?;
        let (id, key) = loop {
            let id = generate_id()?;
            let key = attachment_key(board, &id)?;
            match store.info(&key).await {
                Err(error) if error.kind() == InfoErrorKind::NotFound => break (id, key),
                Err(error) => return Err(error.into()),
                Ok(_) => continue,
            }
        };
        let attachment = Attachment {
            id,
            name,
            content_type,
            size: bytes.len() as u64,
            uploader: principal_to_proto(&caller.access.principal).into(),
            ..Default::default()
        };
        let stored = StoredAttachment::new(attachment, caller.access.principal.clone());
        store
            .put(
                ObjectMetadata {
                    name: key,
                    description: Some(serde_json::to_string(&stored)?),
                    ..Default::default()
                },
                &mut Cursor::new(bytes),
            )
            .await?;
        Ok(stored.attachment)
    }

    pub async fn download_attachment(&self, board: &str, caller: &Caller, id: &str) -> Result<(Attachment, Vec<u8>)> {
        let (attachment, object) = self.open_attachment(board, caller, id).await?;
        let mut bytes = Vec::with_capacity(
            usize::try_from(attachment.size).context("attachment size is outside the supported range")?,
        );
        object.take(attachment.size + 1).read_to_end(&mut bytes).await?;
        ensure!(bytes.len() as u64 == attachment.size, "incomplete attachment");
        Ok((attachment, bytes))
    }

    pub async fn open_attachment(&self, board: &str, caller: &Caller, id: &str) -> Result<(Attachment, Object)> {
        self.open_attachment_scoped(board, caller, id, None).await
    }

    pub async fn open_attachment_scoped(
        &self,
        board: &str,
        caller: &Caller,
        id: &str,
        scope: Option<&GrantScope>,
    ) -> Result<(Attachment, Object)> {
        let (attachment, key) = self.readable_attachment(board, caller, id, None, scope).await?;
        let Some(key) = key else {
            return Err(AttachmentError::Missing.into());
        };
        let object = match self.attachment_blobs().await?.get(key).await {
            Ok(object) => object,
            Err(error) if error.kind() == GetErrorKind::NotFound => {
                return Err(AttachmentError::Missing.into());
            }
            Err(error) => return Err(error.into()),
        };
        Ok((attachment, object))
    }

    async fn authorize_attachment_upload(&self, board: &str, caller: &Caller) -> Result<()> {
        let state = self.board_state(board).await?;
        ensure!(
            state.name().is_some()
                && state
                    .access_summary(&caller.access)
                    .values()
                    .any(|permissions| permissions.contains(&Permission::Post)),
            AccessError::Denied
        );
        Ok(())
    }

    pub(crate) async fn attachments_for_message(
        &self,
        board: &str,
        caller: &Caller,
        destination: &ChannelPath,
        claims: &AttachmentClaims,
    ) -> Result<Vec<Attachment>> {
        ensure!(
            claims.ids.len() <= ATTACHMENTS_PER_MESSAGE_LIMIT,
            crate::InvalidRequest("a message carries at most 10 attachments")
        );
        let origin = claims.same_channel_only.then_some(destination);
        let mut seen = BTreeSet::new();
        let mut attachments = Vec::new();
        for id in claims.ids.iter().filter(|id| seen.insert(id.as_str())) {
            attachments.push(self.readable_attachment(board, caller, id, origin, None).await?.0);
        }
        Ok(attachments)
    }

    async fn readable_attachment(
        &self,
        board: &str,
        caller: &Caller,
        id: &str,
        channel: Option<&ChannelPath>,
        scope: Option<&GrantScope>,
    ) -> Result<(Attachment, Option<String>)> {
        if let Some(attachment) = self
            .readable_provider_attachment(board, caller, id, channel, scope)
            .await?
        {
            return Ok((attachment, None));
        }
        let mut key = attachment_key(board, id)?;
        let state = self.board_state(board).await?;
        let access = state.access_summary(&caller.access);
        ensure!(
            state.name().is_some() && access.values().any(|permissions| !permissions.is_empty()),
            AttachmentError::Missing
        );
        let store = self.attachment_blobs().await?;
        let info = match attachment_info(store, &key).await {
            Ok(info) => info,
            Err(error) if matches!(error.downcast_ref::<AttachmentError>(), Some(AttachmentError::Missing)) => {
                key = self
                    .finished_attachment_key(board, id)
                    .await?
                    .ok_or(AttachmentError::Missing)?;
                attachment_info(store, &key).await?
            }
            Err(error) => return Err(error),
        };
        let attachment = attachment_from_info(&info)?;
        let scope_reads_all = scope.is_none_or(|scope| {
            scope
                .get(&ChannelPattern::Everywhere)
                .is_some_and(|permissions| permissions.contains(&Permission::Read))
                && scope
                    .values()
                    .all(|permissions| permissions.contains(&Permission::Read))
        });
        let reads_all = channel.is_none()
            && scope_reads_all
            && access
                .get("*")
                .is_some_and(|permissions| permissions.contains(&Permission::Read))
            && access
                .values()
                .all(|permissions| permissions.contains(&Permission::Read));
        ensure!(
            attachment.uploader.as_option() == Some(&principal_to_proto(&caller.access.principal))
                || reads_all
                || self.has_readable_reference(board, caller, id, channel, scope).await?,
            AttachmentError::Missing
        );
        ensure!(
            attachment.id == id
                && attachment.size == info.size as u64
                && attachment.size <= DIRECT_ATTACHMENT_LIMIT as u64,
            "attachment record does not match stored bytes"
        );
        Ok((attachment, Some(key)))
    }

    /// Finds a provider attachment in Board state and authorizes it without
    /// opening the blob bucket, which holds direct uploads only.
    async fn readable_provider_attachment(
        &self,
        board: &str,
        caller: &Caller,
        id: &str,
        channel: Option<&ChannelPath>,
        scope: Option<&GrantScope>,
    ) -> Result<Option<Attachment>> {
        let state = self.board_state(board).await?;
        let access = state.access_summary(&caller.access);
        ensure!(
            state.name().is_some() && access.values().any(|permissions| !permissions.is_empty()),
            AttachmentError::Missing
        );
        for thread in crate::lookup_index::attachments::thread_candidates(self, board, id).await? {
            let state = match self.read_thread(board, caller, &thread).await {
                Ok(state) => state,
                Err(error)
                    if matches!(error.downcast_ref::<AccessError>(), Some(AccessError::Denied))
                        || matches!(error.downcast_ref::<ThreadError>(), Some(ThreadError::NoThread)) =>
                {
                    continue;
                }
                Err(error) => return Err(error),
            };
            if !channel.is_none_or(|expected| state.channel.as_deref() == Some(expected.as_str()))
                || !scope.is_none_or(|scope| {
                    state
                        .channel
                        .as_deref()
                        .and_then(|channel| channel.parse().ok())
                        .is_some_and(|channel| scope_reads_channel(scope, channel))
                })
            {
                continue;
            }
            let found = state.messages().find_map(|message| {
                message
                    .content
                    .as_option()
                    .and_then(|content| content.attachments.iter().find(|file| file.id == id))
                    .filter(|file| matches!(file.source.as_ref(), Some(Source::Provider(_))))
            });
            if let Some(attachment) = found {
                return Ok(Some(attachment.clone()));
            }
        }
        Ok(None)
    }

    async fn has_readable_reference(
        &self,
        board: &str,
        caller: &Caller,
        attachment: &str,
        channel: Option<&ChannelPath>,
        scope: Option<&GrantScope>,
    ) -> Result<bool> {
        let candidates = crate::lookup_index::attachments::thread_candidates(self, board, attachment).await?;
        for thread in candidates {
            let state = match self.read_thread(board, caller, &thread).await {
                Ok(state) => state,
                Err(error)
                    if matches!(error.downcast_ref::<AccessError>(), Some(AccessError::Denied))
                        || matches!(error.downcast_ref::<ThreadError>(), Some(ThreadError::NoThread)) =>
                {
                    continue;
                }
                Err(error) => return Err(error),
            };
            if channel.is_none_or(|expected| state.channel.as_deref() == Some(expected.as_str()))
                && scope.is_none_or(|scope| {
                    state
                        .channel
                        .as_deref()
                        .and_then(|channel| channel.parse().ok())
                        .is_some_and(|channel| scope_reads_channel(scope, channel))
                })
                && state.messages().any(|message| {
                    message
                        .content
                        .as_option()
                        .is_some_and(|content| content.attachments.iter().any(|file| file.id == attachment))
                })
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Copy a referenced attachment into this store's board-local namespace.
    /// Returns false when an identical destination object already exists.
    pub(crate) async fn copy_attachment_for_transfer(
        &self,
        source: &Store,
        source_board: &str,
        destination_board: &str,
        id: &str,
    ) -> Result<bool> {
        board_id(source_board)?;
        board_id(destination_board)?;
        let source_key = attachment_key(source_board, id)?;
        let destination_key = attachment_key(destination_board, id)?;
        let source_store = source.attachment_blobs().await?;
        let (source_info, source_key) = match attachment_info(source_store, &source_key).await {
            Ok(info) => (info, source_key),
            Err(error) if missing_attachment(&error) => {
                let key = source
                    .finished_attachment_key(source_board, id)
                    .await?
                    .ok_or(AttachmentError::Missing)?;
                let info = attachment_info(source_store, &key).await?;
                (info, key)
            }
            Err(error) => return Err(error),
        };
        let stored = attachment_from_info(&source_info)?;
        ensure!(stored.id == id, "attachment record does not match stored bytes");
        let uploader = stored
            .uploader
            .as_option()
            .and_then(principal_from_proto)
            .context("attachment record has no uploader")?;
        let bytes = read_blob(source_store, &source_key, source_info.size).await?;
        let destination_store = self.attachment_blobs().await?;
        match attachment_info(destination_store, &destination_key).await {
            Ok(info) => {
                let existing = attachment_from_info(&info)?;
                let existing_bytes = read_blob(destination_store, &destination_key, info.size).await?;
                ensure!(
                    existing == stored && existing_bytes == bytes,
                    "attachment identifier collision"
                );
                return Ok(false);
            }
            Err(error) if missing_attachment(&error) => {}
            Err(error) => return Err(error),
        }
        destination_store
            .put(
                ObjectMetadata {
                    name: destination_key,
                    description: Some(serde_json::to_string(&StoredAttachment::new(stored, uploader))?),
                    ..Default::default()
                },
                &mut Cursor::new(bytes),
            )
            .await?;
        Ok(true)
    }
}

fn missing_attachment(error: &anyhow::Error) -> bool {
    matches!(error.downcast_ref::<AttachmentError>(), Some(AttachmentError::Missing))
}

fn attachment_from_info(info: &ObjectInfo) -> Result<Attachment> {
    let record: StoredAttachmentRecord =
        serde_json::from_str(info.description.as_deref().context("attachment record is missing")?)?;
    let attachment = match record {
        StoredAttachmentRecord::Wrapped(stored) => stored.into_attachment(),
        StoredAttachmentRecord::Bare(attachment) => attachment,
    };
    ensure!(
        attachment.size == info.size as u64,
        "attachment record does not match stored bytes"
    );
    Ok(attachment)
}

async fn read_blob(store: &ObjectStore, key: &str, size: usize) -> Result<Vec<u8>> {
    let object = store.get(key).await?;
    let mut bytes = Vec::with_capacity(size);
    object.take(size as u64 + 1).read_to_end(&mut bytes).await?;
    ensure!(bytes.len() == size, "incomplete attachment");
    Ok(bytes)
}

fn scope_reads_channel(scope: &GrantScope, channel: ChannelPath) -> bool {
    let target = ChannelPattern::Exact(channel);
    scope
        .iter()
        .filter_map(|(pattern, permissions)| pattern.rank_at(&target).map(|rank| (rank, permissions)))
        .max_by_key(|(rank, _)| *rank)
        .is_some_and(|(_, permissions)| permissions.contains(&Permission::Read))
}

async fn attachment_info(store: &ObjectStore, key: &str) -> Result<ObjectInfo> {
    match store.info(key).await {
        Ok(info) if !info.deleted => Ok(info),
        Ok(_) => Err(AttachmentError::Missing.into()),
        Err(error) if error.kind() == InfoErrorKind::NotFound => Err(AttachmentError::Missing.into()),
        Err(error) => Err(error.into()),
    }
}

fn attachment_key(board: &str, id: &str) -> Result<String> {
    board_id(board)?;
    ensure!(valid_attachment_id(id), AttachmentError::Missing);
    Ok(format!("{board}/{id}"))
}

pub fn valid_attachment_id(id: &str) -> bool {
    id.len() == 22
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn generate_id() -> Result<String> {
    loop {
        let mut random = [0; 16];
        getrandom::fill(&mut random).map_err(|_| anyhow!("attachment ID entropy unavailable"))?;
        let id = URL_SAFE_NO_PAD.encode(random);
        if !id.starts_with('-') {
            return Ok(id);
        }
    }
}

static INVISIBLE: LazyLock<Result<regex::Regex, regex::Error>> =
    LazyLock::new(|| regex::Regex::new(r"[\p{Cf}\u{2028}\u{2029}]"));

fn attachment_name(name: Option<&str>) -> Result<String> {
    let name: String = name
        .unwrap_or_default()
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_ascii_control())
        .collect();
    let mut units = 0;
    let name: String = name
        .trim()
        .chars()
        .take_while(|c| {
            units += c.len_utf16();
            units <= 255
        })
        .collect();
    ensure!(!name.starts_with('.'), AttachmentError::DotFile);
    ensure!(
        INVISIBLE.as_ref().is_ok_and(|regex| !regex.is_match(&name)),
        AttachmentError::InvisibleName
    );
    Ok(if name.is_empty() { "file".into() } else { name })
}

fn media_type(content_type: Option<&str>) -> String {
    let value = content_type
        .unwrap_or_default()
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let mime_token = |part: &str| {
        part.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&b))
    };
    if value.len() <= 255
        && value
            .split_once('/')
            .is_some_and(|(a, b)| mime_token(a) && mime_token(b))
    {
        value
    } else {
        "application/octet-stream".into()
    }
}
