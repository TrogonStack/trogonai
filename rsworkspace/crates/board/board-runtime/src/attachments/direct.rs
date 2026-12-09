use anyhow::{Result, anyhow, ensure};
use async_nats::jetstream::{kv, object_store::ObjectMetadata};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use board_domain::{
    attachment_upload::{UploadAction, UploadCommand, UploadError, UploadStage, UploadState, UploadTicket},
    board::Principal,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::{fs::File, io::AsyncSeekExt};
use trogon_decider_runtime::{CommandError, CommandExecution, ConflictRetryLimit};
use trogonai_proto::board::uploads::v1;

use super::{
    Attachment, AttachmentError, StoredAttachment, attachment_info, attachment_name, generate_id, media_type,
    valid_attachment_id,
};
use crate::{Store, access::Caller, board_id, constants::LEGACY_UPLOADS_BUCKET, handles::now, legacy_bucket};

mod constants;
#[cfg(test)]
pub(crate) mod import_test_hook;
#[cfg(test)]
mod tests;
pub use constants::DIRECT_ATTACHMENT_LIMIT;
use constants::{IMPORT_ROUNDS, TICKET_LIFETIME};

/// A payload request the upload ticket admitted. The ticket's expiry is judged once, when the
/// request is admitted, so bytes that were still streaming when the ticket expired land.
pub struct UploadAdmission {
    board: String,
    id: String,
    key: String,
    content_type: String,
    limit: usize,
}

impl std::fmt::Debug for UploadAdmission {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The upload key is a bearer capability, so it never reaches a log.
        formatter
            .debug_struct("UploadAdmission")
            .field("board", &self.board)
            .field("id", &self.id)
            .field("content_type", &self.content_type)
            .field("limit", &self.limit)
            .finish_non_exhaustive()
    }
}

impl UploadAdmission {
    /// The most bytes the admitted payload may carry.
    pub fn limit(&self) -> usize {
        self.limit
    }
}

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

/// Legacy KV ticket shape, decoded only to import it into the upload stream.
#[derive(Deserialize)]
struct LegacyTicket {
    attachment: Attachment,
    uploader: Principal,
    proof: [u8; 32],
    expires_at: u64,
    state: LegacyStage,
}

#[derive(Deserialize)]
enum LegacyStage {
    Pending,
    Uploaded(String),
    Finished(String),
}

impl From<LegacyTicket> for (UploadTicket, UploadStage) {
    fn from(legacy: LegacyTicket) -> Self {
        (
            UploadTicket {
                attachment: legacy.attachment,
                uploader: legacy.uploader,
                proof: legacy.proof,
                expires_at: legacy.expires_at,
            },
            match legacy.state {
                LegacyStage::Pending => UploadStage::Pending,
                LegacyStage::Uploaded(key) => UploadStage::Uploaded(key),
                LegacyStage::Finished(key) => UploadStage::Finished(key),
            },
        )
    }
}

impl Store {
    /// Appends to one upload stream. Domain rejections come back in the inner result.
    async fn run_upload(&self, command: &UploadCommand) -> Result<Result<UploadState, UploadError>> {
        let store = self.uploads.store()?;
        let result = Box::pin(
            CommandExecution::new(&store, command)
                .with_conflict_retry(ConflictRetryLimit::try_new(10)?)
                .execute(),
        )
        .await;
        match result {
            Ok(out) => Ok(Ok(out.state)),
            Err(CommandError::Decide(error) | CommandError::Evolve(error)) => Ok(Err(error)),
            Err(error) => Err(error.into()),
        }
    }

    /// Reads one upload's ticket and stage from the retired bucket, if it holds one.
    async fn legacy_upload(&self, key: &str) -> Result<Option<(UploadTicket, UploadStage)>> {
        let Some(bucket) = legacy_bucket::open(self.uploads.js(), LEGACY_UPLOADS_BUCKET).await? else {
            return Ok(None);
        };
        let Some(entry) = bucket.entry(key).await? else {
            return Ok(None);
        };
        if entry.operation != kv::Operation::Put {
            return Ok(None);
        }
        Ok(Some(serde_json::from_slice::<LegacyTicket>(&entry.value)?.into()))
    }

    /// Reads one upload, importing its legacy stored ticket until the stream holds the ticket's
    /// latest stage. An imported upload keeps catching up until the legacy ticket finishes, so a
    /// legacy finish that lands after an import is never hidden behind the imported stage.
    async fn upload(&self, board: &str, id: &str) -> Result<UploadState> {
        let key = upload_key(board, id)?;
        for _ in 0..IMPORT_ROUNDS {
            let state = self.uploads.state::<UploadState, v1::UploadEvent>(&key).await?;
            if state.ticket().is_some()
                && (!state.imported() || matches!(state.stage(), Some(UploadStage::Finished(_))))
            {
                return Ok(state);
            }
            let Some(legacy) = self.legacy_upload(&key).await? else {
                return Ok(state);
            };
            #[cfg(test)]
            if let Some(hook) = import_test_hook::get() {
                hook.hold(&key).await;
            }
            let (ticket, stage) = legacy.clone();
            let command = UploadCommand {
                key: key.clone(),
                action: UploadAction::Import { ticket, stage },
            };
            let state = match self.run_upload(&command).await? {
                Ok(state) => state,
                Err(UploadError::AlreadyStarted) => self.uploads.state(&key).await?,
                Err(error) => return Err(error.into()),
            };
            // The legacy ticket may have moved on while it was imported; import its newer stage.
            if self.legacy_upload(&key).await?.as_ref() != Some(&legacy) {
                continue;
            }
            return Ok(state);
        }
        self.uploads.state(&key).await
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
        loop {
            let id = generate_id()?;
            let command = UploadCommand {
                key: upload_key(board, &id)?,
                action: UploadAction::Start(UploadTicket {
                    attachment: Attachment {
                        id: id.clone(),
                        name: name.clone(),
                        content_type: content_type.clone(),
                        size: size as u64,
                    },
                    uploader: caller.access.principal.clone(),
                    proof,
                    expires_at,
                }),
            };
            match self.run_upload(&command).await? {
                Ok(_) => {
                    return Ok(DirectUpload {
                        id,
                        content_type,
                        key,
                        expires_at: expires,
                    });
                }
                Err(UploadError::AlreadyStarted) => continue,
                Err(error) => return Err(error.into()),
            }
        }
    }

    async fn pending_upload(&self, board: &str, id: &str, key: &str, content_type: &str) -> Result<UploadTicket> {
        ensure!(key.len() == 43, DirectUploadError::Missing);
        let state = self.upload(board, id).await?;
        let (Some(ticket), Some(stage)) = (state.ticket(), state.stage()) else {
            return Err(DirectUploadError::Missing.into());
        };
        let proof: [u8; 32] = Sha256::digest(key.as_bytes()).into();
        ensure!(bool::from(ticket.proof.ct_eq(&proof)), DirectUploadError::Missing);
        // The ticket's expiry is judged once, when a request is admitted.
        ensure!(*stage == UploadStage::Pending, DirectUploadError::AlreadyUploaded);
        ensure!(
            content_type == ticket.attachment.content_type,
            DirectUploadError::ContentType
        );
        Ok(ticket.clone())
    }

    /// Admits a payload request for a pending upload whose ticket has not expired.
    pub async fn admit_attachment_upload(
        &self,
        board: &str,
        id: &str,
        key: &str,
        content_type: &str,
    ) -> Result<UploadAdmission> {
        let ticket = self.pending_upload(board, id, key, content_type).await?;
        ensure!(now()? < ticket.expires_at, DirectUploadError::Missing);
        Ok(UploadAdmission {
            board: board.to_owned(),
            id: id.to_owned(),
            key: key.to_owned(),
            content_type: content_type.to_owned(),
            limit: ticket
                .attachment
                .size
                .try_into()
                .map_err(|_| anyhow::anyhow!("attachment size is outside the supported range"))?,
        })
    }

    /// Stores the payload of an admitted request and selects it for the upload.
    pub async fn upload_attachment_payload(&self, admission: &UploadAdmission, file: &mut File) -> Result<()> {
        let UploadAdmission {
            board,
            id,
            key,
            content_type,
            ..
        } = admission;
        let (board, id) = (board.as_str(), id.as_str());
        let ticket = self.pending_upload(board, id, key, content_type).await?;
        let size = file.metadata().await?.len();
        ensure!(size <= ticket.attachment.size, AttachmentError::TooLarge);
        file.rewind().await?;

        let store = self.attachment_blobs().await?;
        // Separate attempt names keep concurrent payloads immutable before the upload selects one.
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
        let command = UploadCommand {
            key: upload_key(board, id)?,
            action: UploadAction::Select {
                object_key: object_key.clone(),
            },
        };
        match self.run_upload(&command).await {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(error)) => {
                let _ = store.delete(&object_key).await;
                Err(direct_error(error))
            }
            Err(error) => {
                // An acknowledgement lost after the append cannot make us remove a selected object.
                if self.upload(board, id).await?.stage().and_then(UploadStage::object_key) == Some(object_key.as_str())
                {
                    Ok(())
                } else {
                    Err(error)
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
        let state = self.upload(board, id).await?;
        let (Some(ticket), Some(stage)) = (state.ticket(), state.stage()) else {
            return Err(DirectUploadError::Missing.into());
        };
        ensure!(ticket.uploader == caller.access.principal, DirectUploadError::Missing);
        let object_key = match stage {
            UploadStage::Pending => return Err(DirectUploadError::NotUploaded.into()),
            UploadStage::Finished(_) => return Ok(ticket.attachment.clone()),
            UploadStage::Uploaded(object_key) => object_key,
        };
        let object = attachment_info(self.attachment_blobs().await?, object_key).await?;
        ensure!(
            ticket.attachment.size == object.size as u64,
            DirectUploadError::SizeMismatch
        );
        let command = UploadCommand {
            key: upload_key(board, id)?,
            action: UploadAction::Finish {
                object_key: object_key.clone(),
            },
        };
        match self.run_upload(&command).await? {
            Ok(_) | Err(UploadError::AlreadyFinished) => Ok(ticket.attachment.clone()),
            Err(error) => Err(direct_error(error)),
        }
    }

    pub(super) async fn finished_attachment_key(&self, board: &str, id: &str) -> Result<Option<String>> {
        Ok(match self.upload(board, id).await?.stage() {
            Some(UploadStage::Finished(key)) => Some(key.clone()),
            _ => None,
        })
    }
}

fn upload_key(board: &str, id: &str) -> Result<String> {
    board_id(board)?;
    ensure!(valid_attachment_id(id), DirectUploadError::Missing);
    Ok(format!("{board}.{id}"))
}

/// Reports a domain rejection as the error callers of the upload endpoints already handle.
fn direct_error(error: UploadError) -> anyhow::Error {
    match error {
        UploadError::Missing => DirectUploadError::Missing.into(),
        UploadError::AlreadyUploaded => DirectUploadError::AlreadyUploaded.into(),
        UploadError::NotUploaded => DirectUploadError::NotUploaded.into(),
        error => error.into(),
    }
}
