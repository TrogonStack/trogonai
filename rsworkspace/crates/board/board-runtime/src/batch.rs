use crate::Store;
use anyhow::{Result, ensure};
use trogon_decider_nats::{StreamStoreError, StreamSubject, append_stream};
use trogon_decider_runtime::{Event, Headers};
use trogon_std::{NowV7, UuidV7Generator};

pub(crate) struct SubjectEvent {
    kind: &'static str,
    bytes: Vec<u8>,
}

impl SubjectEvent {
    pub(crate) fn encoded(kind: &'static str, bytes: Vec<u8>) -> Self {
        Self { kind, bytes }
    }
}

impl Store {
    pub(crate) async fn append_subject_batch_at(
        &self,
        head: u64,
        subject: &str,
        actor: &str,
        batch: &[SubjectEvent],
    ) -> Result<bool> {
        ensure!(!batch.is_empty(), "empty Board event batch");
        let subject = StreamSubject::new(subject)?;
        let id = UuidV7Generator.now_v7().to_string();
        let actor = actor.parse::<async_nats::HeaderValue>()?;
        for (i, event) in batch.iter().enumerate() {
            let mut headers = async_nats::HeaderMap::new();
            headers.insert("Nats-Msg-Id", UuidV7Generator.now_v7().to_string());
            headers.insert("Trogon-Event-Type", event.kind);
            headers.insert("Trogon-Header-actor", actor.clone());
            headers.insert("Nats-Batch-Id", id.as_str());
            headers.insert("Nats-Batch-Sequence", (i + 1).to_string());
            if i == 0 {
                headers.insert("Nats-Expected-Last-Sequence", head.to_string());
            }
            let final_record = i + 1 == batch.len();
            if final_record {
                headers.insert("Nats-Batch-Commit", "1");
            }
            let ack = self
                .js
                .client()
                .request_with_headers(subject.clone(), headers, event.bytes.clone().into())
                .await?;
            if ack.payload.is_empty() && !final_record {
                continue;
            }
            let ack: serde_json::Value = serde_json::from_slice(&ack.payload)?;
            if let Some(error) = ack.get("error") {
                if matches!(error["err_code"].as_u64(), Some(10071 | 10164)) {
                    return Ok(false);
                }
                anyhow::bail!("event batch rejected by JetStream: {}", error["description"]);
            }
            ensure!(
                final_record && ack["seq"].as_u64().is_some(),
                "invalid event batch acknowledgement"
            );
        }
        Ok(true)
    }

    pub(crate) async fn append_after_subject_sequence(
        &self,
        subject: &str,
        sequence: u64,
        actor: &str,
        events: Vec<SubjectEvent>,
    ) -> Result<bool> {
        let headers = Headers::from_entries([("actor", actor)])?;
        let events = events
            .into_iter()
            .map(|event| Event {
                id: UuidV7Generator.now_v7().into(),
                r#type: event.kind.into(),
                content: event.bytes,
                headers: headers.clone(),
            })
            .collect::<Vec<_>>();
        match append_stream(&self.js, StreamSubject::new(subject)?, Some(sequence), &events).await {
            Ok(_) => Ok(true),
            Err(StreamStoreError::WrongExpectedVersion) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }
}
