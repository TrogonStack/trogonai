//! A lost reply must never turn a retry into a second billable provider request.
use async_nats::header::{NATS_EXPECTED_LAST_SUBJECT_SEQUENCE, NATS_EXPECTED_STREAM};
use async_nats::jetstream::{
    Context,
    stream::{Config, Stream},
};
use buffa::Message;
use grpc_nats_micro::ServiceFault;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use trogon_decider_nats::require_protected_history;
use trogon_decider_runtime::CommandId;
use trogon_provider_gateway::provider_connection::commands::domain::ProviderValidationId;

use super::{Request, conflict, ineligible};
use crate::settings_rpc::{Caller, SettingsError, unavailable};

pub(crate) const STREAM: &str = "PROVIDER_VALIDATION_COMMANDS";
pub(crate) const SUBJECTS: &str = "model-access.validation.commands.*.*";

pub(crate) struct Commands {
    context: Context,
    stream: Stream,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    fingerprint: String,
    outcome: Outcome,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Started,
    Publishing(String),
    Validated(String),
    Failed,
}

/// Only the owner of a fresh Started record can reserve its receipt.
pub(crate) struct Claim<'a> {
    ledger: &'a Commands,
    subject: String,
    position: u64,
    record: Record,
}

impl Claim<'_> {
    pub(crate) async fn link(&mut self, id: ProviderValidationId) -> Result<(), ServiceFault> {
        if !matches!(self.record.outcome, Outcome::Started) {
            return Err(conflict());
        }
        self.record.outcome = Outcome::Publishing(id.to_string());
        self.position = self.ledger.append(&self.subject, self.position, &self.record).await?;
        Ok(())
    }
}

/// A link alone cannot authorize activation. The service must verify the
/// protected receipt against current state before returning it to the caller.
pub(crate) struct Candidate {
    pub(crate) id: ProviderValidationId,
    pub(crate) publishing: bool,
}

fn protected(config: &Config) -> bool {
    config.name == STREAM
        && config.subjects == [SUBJECTS]
        && config.mirror.is_none()
        && config.sources.as_ref().is_none_or(Vec::is_empty)
        && config.republish.is_none()
        && require_protected_history(config).is_ok()
}

impl Commands {
    pub(crate) async fn open(js: &Context) -> Result<Self, SettingsError> {
        let stream = js.get_stream(STREAM).await.map_err(|_| SettingsError::History)?;
        if !protected(&stream.cached_info().config) {
            return Err(SettingsError::History);
        }
        Ok(Self {
            context: js.clone(),
            stream,
        })
    }

    async fn append(&self, subject: &str, previous: u64, record: &Record) -> Result<u64, ServiceFault> {
        let mut headers = async_nats::HeaderMap::new();
        headers.insert(NATS_EXPECTED_STREAM, STREAM);
        headers.insert(NATS_EXPECTED_LAST_SUBJECT_SEQUENCE, previous.to_string());
        let body = serde_json::to_vec(record).map_err(|_| unavailable())?;
        let ack = self
            .context
            .publish_with_headers(subject.to_owned(), headers, body.into())
            .await
            .map_err(|_| unavailable())?
            .await
            .map_err(|_| unavailable())?;
        if ack.stream != STREAM || ack.sequence <= previous || ack.duplicate {
            return Err(unavailable());
        }
        Ok(ack.sequence)
    }

    pub(crate) async fn once(
        &self,
        caller: &Caller,
        id: CommandId,
        request: &Request,
        probe: impl AsyncFnOnce(&mut Claim<'_>) -> Result<ProviderValidationId, ServiceFault>,
    ) -> Result<Candidate, ServiceFault> {
        let subject = format!("model-access.validation.commands.{}.{id}", caller.tenant);
        let fingerprint = hex::encode(
            Sha256::new()
                .chain_update(caller.person.id().as_str().as_bytes())
                .chain_update([0])
                .chain_update(request.encode_to_vec())
                .finalize(),
        );
        let info = self.stream.get_info().await.map_err(|_| unavailable())?;
        if !protected(&info.config) {
            return Err(unavailable());
        }
        let record = Record {
            fingerprint,
            outcome: Outcome::Started,
        };
        let Ok(position) = self.append(&subject, 0, &record).await else {
            // An ambiguous claim or a concurrent delivery is never authority to probe.
            let message = self
                .stream
                .get_last_raw_message_by_subject(&subject)
                .await
                .map_err(|_| unavailable())?;
            if message.subject.as_str() != subject || message.payload.len() > 1024 {
                return Err(unavailable());
            }
            let stored: Record = serde_json::from_slice(&message.payload).map_err(|_| unavailable())?;
            if stored.fingerprint != record.fingerprint {
                return Err(conflict());
            }
            return match stored.outcome {
                Outcome::Started => Err(unavailable()),
                Outcome::Failed => Err(ineligible()),
                Outcome::Publishing(id) => Ok(Candidate {
                    id: ProviderValidationId::parse(id).map_err(|_| unavailable())?,
                    publishing: true,
                }),
                Outcome::Validated(id) => Ok(Candidate {
                    id: ProviderValidationId::parse(id).map_err(|_| unavailable())?,
                    publishing: false,
                }),
            };
        };
        let mut claim = Claim {
            ledger: self,
            subject,
            position,
            record,
        };
        let id = match probe(&mut claim).await {
            Ok(id) => id,
            Err(error) => {
                // A lost publication acknowledgement must leave the exact link recoverable.
                if matches!(claim.record.outcome, Outcome::Started) {
                    claim.record.outcome = Outcome::Failed;
                    self.append(&claim.subject, claim.position, &claim.record).await?;
                }
                return Err(error);
            }
        };
        if !matches!(&claim.record.outcome, Outcome::Publishing(link) if link == id.as_str()) {
            return Err(unavailable());
        }
        claim.record.outcome = Outcome::Validated(id.to_string());
        self.append(&claim.subject, claim.position, &claim.record).await?;
        Ok(Candidate { id, publishing: false })
    }
}

#[cfg(test)]
mod tests;
