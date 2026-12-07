use anyhow::{Result, anyhow, ensure};
use async_nats::jetstream::{kv, object_store::ObjectMetadata};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use board_domain::board::Principal;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::{fs::File, io::AsyncSeekExt};
use trogon_decider_nats::ensure_bucket;

use super::{
    Attachment, AttachmentError, StoredAttachment, attachment_info, attachment_name, generate_id, media_type,
    valid_attachment_id,
};
use crate::{Store, access::Caller, board_id, handles::now};

mod constants;
pub use constants::DIRECT_ATTACHMENT_LIMIT;
use constants::{TICKET_BUCKET, TICKET_LIFETIME};

pub struct DirectUpload {
    pub id: String,
    pub content_type: String,
    pub key: String,
    pub expires_at: String,
}

#[derive(Debug, thiserror::Error)]
pub enum DirectUploadError {
    #[error("direct uploads are at most 100 MB")]
    TooLarge,
    #[error("upload not found")]
    Missing,
    #[error("the upload already has bytes")]
    AlreadyUploaded,
    #[error("no bytes have been uploaded yet")]
    NotUploaded,
    #[error("stored bytes do not match the size in the upload ticket")]
    SizeMismatch,
    #[error("content-type must match the upload ticket")]
    ContentType,
}

#[derive(Clone, Deserialize, Serialize)]
struct Ticket {
    attachment: Attachment,
    uploader: Principal,
    proof: [u8; 32],
    expires_at: u64,
    state: UploadState,
}

#[derive(Clone, Deserialize, Serialize)]
enum UploadState {
    Pending,
    Uploaded(String),
    Finished(String),
}

impl UploadState {
    fn object_key(&self) -> Option<&str> {
        match self {
            Self::Pending => None,
            Self::Uploaded(key) | Self::Finished(key) => Some(key),
        }
    }
}

impl Store {
    async fn direct_uploads(&self) -> Result<&kv::Store> {
        self.attachment_uploads
            .get_or_try_init(|| async {
                Ok(ensure_bucket(
                    &self.js,
                    kv::Config {
                        bucket: TICKET_BUCKET.into(),
                        history: 1,
                        ..Default::default()
                    },
                )
                .await?)
            })
            .await
    }

    async fn upload_ticket(&self, board: &str, id: &str) -> Result<Option<(Ticket, u64)>> {
        let Some(entry) = self.direct_uploads().await?.entry(ticket_key(board, id)?).await? else {
            return Ok(None);
        };
        if entry.operation != kv::Operation::Put {
            return Ok(None);
        }
        Ok(Some((serde_json::from_slice(&entry.value)?, entry.revision)))
    }

    pub async fn start_attachment_upload(
        &self,
        board: &str,
        caller: &Caller,
        name: Option<&str>,
        content_type: Option<&str>,
        size: usize,
    ) -> Result<DirectUpload> {
        self.authorize_attachment_upload(board, caller).await?;
        ensure!(size > 0, AttachmentError::Empty);
        ensure!(size <= DIRECT_ATTACHMENT_LIMIT, DirectUploadError::TooLarge);
        let name = attachment_name(name)?;
        let content_type = media_type(content_type);
        let expires_at = now()? + TICKET_LIFETIME;
        let expires = chrono::DateTime::from_timestamp(i64::try_from(expires_at)?, 0)
            .ok_or_else(|| anyhow!("upload expiry is outside the supported range"))?;
        let expires = expires.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let mut random = [0; 32];
        getrandom::fill(&mut random).map_err(|_| anyhow!("upload capability entropy unavailable"))?;
        let key = URL_SAFE_NO_PAD.encode(random);
        let proof = Sha256::digest(key.as_bytes()).into();
        let bucket = self.direct_uploads().await?;
        loop {
            let id = generate_id()?;
            let record = Ticket {
                attachment: Attachment {
                    id: id.clone(),
                    name: name.clone(),
                    content_type: content_type.clone(),
                    size: size as u64,
                },
                uploader: caller.access.principal.clone(),
                proof,
                expires_at,
                state: UploadState::Pending,
            };
            match bucket
                .create(ticket_key(board, &id)?, serde_json::to_vec(&record)?.into())
                .await
            {
                Ok(_) => {
                    return Ok(DirectUpload {
                        id,
                        content_type,
                        key,
                        expires_at: expires,
                    });
                }
                Err(error) if error.kind() == kv::CreateErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error.into()),
            }
        }
    }

    async fn pending_upload(&self, board: &str, id: &str, key: &str, content_type: &str) -> Result<(Ticket, u64)> {
        ensure!(key.len() == 43, DirectUploadError::Missing);
        let (ticket, revision) = self.upload_ticket(board, id).await?.ok_or(DirectUploadError::Missing)?;
        let proof: [u8; 32] = Sha256::digest(key.as_bytes()).into();
        ensure!(bool::from(ticket.proof.ct_eq(&proof)), DirectUploadError::Missing);
        ensure!(now()? < ticket.expires_at, DirectUploadError::Missing);
        ensure!(
            matches!(ticket.state, UploadState::Pending),
            DirectUploadError::AlreadyUploaded
        );
        ensure!(
            content_type == ticket.attachment.content_type,
            DirectUploadError::ContentType
        );
        Ok((ticket, revision))
    }

    pub async fn attachment_upload_limit(&self, board: &str, id: &str, key: &str, content_type: &str) -> Result<usize> {
        Ok(self
            .pending_upload(board, id, key, content_type)
            .await?
            .0
            .attachment
            .size
            .try_into()
            .map_err(|_| anyhow::anyhow!("attachment size is outside the supported range"))?)
    }

    pub async fn upload_attachment_payload(
        &self,
        board: &str,
        id: &str,
        key: &str,
        content_type: &str,
        file: &mut File,
    ) -> Result<()> {
        let (mut ticket, revision) = self.pending_upload(board, id, key, content_type).await?;
        let size = file.metadata().await?.len();
        ensure!(size <= ticket.attachment.size as u64, AttachmentError::TooLarge);
        file.rewind().await?;

        let store = self.attachment_blobs().await?;
        // Separate attempt names keep concurrent payloads immutable before the ticket chooses one.
        let object_key = format!("{board}/direct/{id}/{}", generate_id()?);
        let metadata = StoredAttachment {
            attachment: ticket.attachment.clone(),
            uploader: ticket.uploader.clone(),
        };
        let object = store
            .put(
                ObjectMetadata {
                    name: object_key.clone(),
                    description: Some(serde_json::to_string(&metadata)?),
                    ..Default::default()
                },
                file,
            )
            .await?;
        ensure!(object.size as u64 == size, DirectUploadError::SizeMismatch);
        ticket.state = UploadState::Uploaded(object_key.clone());
        let bucket = self.direct_uploads().await?;
        let updated = bucket
            .update(ticket_key(board, id)?, serde_json::to_vec(&ticket)?.into(), revision)
            .await;
        match updated {
            Ok(_) => Ok(()),
            Err(error) if error.kind() == kv::UpdateErrorKind::WrongLastRevision => {
                let _ = store.delete(&object_key).await;
                Err(DirectUploadError::AlreadyUploaded.into())
            }
            Err(error) => {
                // An acknowledgement lost after the write cannot make us remove a selected object.
                if self
                    .upload_ticket(board, id)
                    .await?
                    .is_some_and(|(found, _)| found.state.object_key() == Some(object_key.as_str()))
                {
                    Ok(())
                } else {
                    Err(error.into())
                }
            }
        }
    }

    pub async fn finish_attachment_upload(&self, board: &str, caller: &Caller, id: &str) -> Result<Attachment> {
        let board_state = self.board_state(board).await?;
        ensure!(
            board_state.name().is_some()
                && board_state
                    .access_summary(&caller.access)
                    .values()
                    .any(|permissions| !permissions.is_empty()),
            DirectUploadError::Missing
        );
        let bucket = self.direct_uploads().await?;
        let key = ticket_key(board, id)?;
        for _ in 0..8 {
            let (mut ticket, revision) = self.upload_ticket(board, id).await?.ok_or(DirectUploadError::Missing)?;
            ensure!(ticket.uploader == caller.access.principal, DirectUploadError::Missing);
            match &ticket.state {
                UploadState::Pending => return Err(DirectUploadError::NotUploaded.into()),
                UploadState::Finished(_) => return Ok(ticket.attachment),
                UploadState::Uploaded(object_key) => {
                    let object = attachment_info(self.attachment_blobs().await?, object_key).await?;
                    ensure!(
                        ticket.attachment.size == object.size as u64,
                        DirectUploadError::SizeMismatch
                    );
                    ticket.state = UploadState::Finished(object_key.clone());
                    match bucket.update(&key, serde_json::to_vec(&ticket)?.into(), revision).await {
                        Ok(_) => return Ok(ticket.attachment),
                        Err(error) if error.kind() == kv::UpdateErrorKind::WrongLastRevision => {
                            continue;
                        }
                        Err(error) => return Err(error.into()),
                    }
                }
            }
        }
        Err(anyhow!("upload changed concurrently; retry finishing"))
    }

    pub(super) async fn finished_attachment_key(&self, board: &str, id: &str) -> Result<Option<String>> {
        Ok(self
            .upload_ticket(board, id)
            .await?
            .and_then(|(ticket, _)| match ticket.state {
                UploadState::Finished(key) => Some(key),
                _ => None,
            }))
    }
}

fn ticket_key(board: &str, id: &str) -> Result<String> {
    board_id(board)?;
    ensure!(valid_attachment_id(id), DirectUploadError::Missing);
    Ok(format!("{board}.{id}"))
}
