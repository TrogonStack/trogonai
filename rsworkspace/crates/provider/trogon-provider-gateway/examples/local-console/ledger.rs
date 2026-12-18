//! Read the append-only histories in the selected local connection's two NATS
//! accounts. KV snapshots and the Console's recent traces are not event streams.
use super::*;
use aws_lc_rs::hmac;
use jetstream::{Context, message::StreamMessage, stream::Stream};
use serde::Serialize;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use trogon_decider::{EventData, EventDecode, EventType};
use trogon_nats::jetstream::is_get_stream_not_found;

#[path = "ledger/broker.rs"]
mod broker;
#[path = "ledger/gateway.rs"]
mod gateway;

// The order is persisted at enrollment. Append new sources to retain old positions.
const SOURCES: [Source; 11] = [
    Source::Gateway("ACCOUNTS"),
    Source::Gateway("GRANTS"),
    Source::Gateway("CONNECTOR_RELAY_JOURNAL"),
    Source::Gateway("CONNECTION_AUDIT"),
    Source::Broker("BROKER_TEST_EXECUTORS"),
    Source::Broker("SECRETS_CREDENTIAL_HISTORY"),
    Source::Broker("SECRETS_BROKER_ACQUISITION"),
    Source::Broker("SECRETS_BROKER_CUSTODY"),
    Source::Gateway("MODEL_PERMISSIONS"),
    Source::Gateway("PROVIDER_CLAIMS"),
    Source::Gateway("MODEL_EGRESS"),
];

#[derive(Clone, Copy)]
enum Source {
    Gateway(&'static str),
    Broker(&'static str),
}

impl Source {
    fn name(self) -> &'static str {
        match self {
            Self::Gateway(name) | Self::Broker(name) => name,
        }
    }
}

const PAGE_SIZE: usize = 25;
pub(super) type Positions = [u64; SOURCES.len()];

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Detail {
    event: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    operation: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    http_status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    outcome: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    correlation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    relay: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    acquisition: Option<String>,
}

fn decode<E: EventDecode + EventType>(data: EventData<'_>) -> Option<(E, &'static str)> {
    let record = E::decode(data).ok()?.into_decoded()?;
    // Use the codec's static type, never the header. The journal codec accepts
    // multiple variants, so require the envelope and body to agree.
    let kind = record.event_type().ok()?;
    (kind == data.event_type).then_some((record, kind.rsplit_once('.')?.1))
}

fn operation(grant: &str) -> Option<&'static str> {
    let name = match grant.split_once('-') {
        Some((name, suffix)) if uuid::Uuid::try_parse(suffix).is_ok() => name,
        _ => grant,
    };
    match name {
        "models" => Some("models"),
        "grant" => Some("responses"),
        "key" => Some("key"),
        _ => None,
    }
}

fn reference(value: &str) -> Option<String> {
    (!value.is_empty()).then(|| correlation(value))
}

fn correlation(value: &str) -> String {
    hex::encode(&Sha256::digest(value.as_bytes())[..8])
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    source: &'static str,
    position: String,
    occurred_at: String,
    #[serde(flatten)]
    detail: Detail,
}

#[derive(Serialize)]
struct Page {
    total: u64,
    events: Vec<Row>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Cursor {
    total: u64,
    head: Positions,
}

impl Cursor {
    fn encode(&self, key: &hmac::Key) -> Result<String, Code> {
        let mut bytes = serde_json::to_vec(self).map_err(|_| DOWN)?;
        let tag = hmac::sign(key, &bytes);
        bytes.extend_from_slice(tag.as_ref());
        Ok(URL_SAFE_NO_PAD.encode(bytes))
    }

    fn decode(value: &str, key: &hmac::Key) -> Result<Self, Code> {
        if value.len() > 512 {
            return Err(BAD);
        }
        let bytes = URL_SAFE_NO_PAD.decode(value).map_err(|_| BAD)?;
        let (payload, tag) = bytes
            .split_at_checked(bytes.len().checked_sub(32).ok_or(BAD)?)
            .ok_or(BAD)?;
        hmac::verify(key, payload, tag).map_err(|_| BAD)?;
        serde_json::from_slice(payload).map_err(|_| BAD)
    }
}

pub(super) struct Ledger {
    gateway: Context,
    broker: Context,
    start: Positions,
    key: hmac::Key,
}

impl Ledger {
    pub(super) fn new(gateway: Context, broker: Context, start: Positions) -> Self {
        let mut key = Zeroizing::new([0; 32]);
        OsRng.fill_bytes(&mut *key);
        Self {
            gateway,
            broker,
            start,
            key: hmac::Key::new(hmac::HMAC_SHA256, &*key),
        }
    }

    pub(super) async fn begin(&mut self) -> Result<Positions, ()> {
        for (i, source) in SOURCES.into_iter().enumerate() {
            self.start[i] = match self.context(source).get_stream(source.name()).await {
                Ok(stream) => stream.cached_info().state.last_sequence,
                Err(e) if is_get_stream_not_found(&e) => 0,
                Err(_) => return Err(()),
            };
        }
        Ok(self.start)
    }

    fn context(&self, source: Source) -> &Context {
        match source {
            Source::Gateway(_) => &self.gateway,
            Source::Broker(_) => &self.broker,
        }
    }

    pub(super) async fn read(&self, id: &str, before: Option<&str>) -> Reply {
        self.page(id, before, &SOURCES).await
    }

    // Only for a connection verified against the old immutable release.
    pub(super) async fn legacy(&self, id: &str, before: Option<&str>) -> Reply {
        if self.start[8..].iter().any(|n| *n != 0) {
            return Err(DOWN);
        }
        self.page(id, before, &SOURCES[..8]).await
    }

    async fn page(&self, id: &str, before: Option<&str>, sources: &[Source]) -> Reply {
        let cursor = before.map(|s| Cursor::decode(s, &self.key)).transpose()?;
        let mut streams = Vec::with_capacity(SOURCES.len());
        let mut head = Positions::default();
        let mut total: u64 = 0;
        let start = self.start;
        for (i, source) in sources.iter().copied().enumerate() {
            let stream = self.context(source).get_stream(source.name()).await.map_err(|_| DOWN)?;
            let state = &stream.cached_info().state;
            // The local host only appends. Missing or truncated history must
            // never look like an empty or complete ledger.
            if state.messages != state.last_sequence || state.last_sequence < start[i] {
                return Err(DOWN);
            }
            // A legacy link without an enrollment boundary must still identify
            // just one credential and exactly one matching connection.
            if start[i] == 0 && source.name() == "SECRETS_CREDENTIAL_HISTORY" && state.subjects_count != 1 {
                return Err(DOWN);
            }
            if source.name() == "ACCOUNTS" {
                if !matches!(state.last_sequence - start[i], 2 | 3) {
                    return Err(DOWN);
                }
                let mut events = Vec::with_capacity(3);
                for seq in start[i] + 1..=state.last_sequence {
                    events.push(stream.get_raw_message(seq).await.map_err(|_| DOWN)?);
                }
                if !gateway::matches_enrollment(&events, id) {
                    return Err(DOWN);
                }
            }
            head[i] = state.last_sequence;
            total = total.checked_add(head[i] - start[i]).ok_or(DOWN)?;
            streams.push(stream);
        }
        let mut cursor = cursor.unwrap_or(Cursor { total, head });
        let mut heads = Vec::with_capacity(SOURCES.len());
        for (i, stream) in streams.iter().enumerate() {
            if !(start[i]..=head[i]).contains(&cursor.head[i]) {
                return Err(DOWN);
            }
            heads.push(next(stream, start[i], cursor.head[i]).await?);
        }
        // Merge by recorded time with a stable source tie-break. A page reads
        // at most one buffered message per stream plus the rows returned.
        let mut events = Vec::with_capacity(PAGE_SIZE);
        while events.len() < PAGE_SIZE {
            let Some((i, item)) = heads
                .iter_mut()
                .enumerate()
                .filter(|(_, item)| item.is_some())
                .max_by_key(|(i, item)| (item.as_ref().map(|m| m.time), *i))
            else {
                break;
            };
            let message = item.take().ok_or(DOWN)?;
            let source = SOURCES[i];
            let recorded: std::time::SystemTime = message.time.into();
            events.push(Row {
                source: source.name(),
                position: message.sequence.to_string(),
                occurred_at: OffsetDateTime::from(recorded).format(&Rfc3339).map_err(|_| DOWN)?,
                detail: match source {
                    Source::Gateway(name) => gateway::describe(name, &message),
                    Source::Broker(name) => broker::describe(name, &message),
                },
            });
            cursor.head[i] -= 1;
            if events.len() < PAGE_SIZE {
                *item = next(&streams[i], start[i], cursor.head[i]).await?;
            }
        }
        let next = (cursor.head != start).then(|| cursor.encode(&self.key)).transpose()?;
        Ok(Json(Page {
            total: cursor.total,
            events,
            next,
        })
        .into_response())
    }
}

async fn next(stream: &Stream, start: u64, sequence: u64) -> Result<Option<StreamMessage>, Code> {
    if sequence == start {
        return Ok(None);
    }
    let message = stream.get_raw_message(sequence).await.map_err(|_| DOWN)?;
    (message.sequence == sequence).then_some(Some(message)).ok_or(DOWN)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_rejects_reuse_on_another_connection_and_edited_positions() {
        let key = hmac::Key::new(hmac::HMAC_SHA256, random().as_bytes());
        let other = hmac::Key::new(hmac::HMAC_SHA256, random().as_bytes());
        let page = Cursor {
            head: [u64::MAX; SOURCES.len()],
            total: u64::MAX,
        };
        let encoded = page.encode(&key).unwrap();
        assert!(encoded.len() <= 512);
        let restored = Cursor::decode(&encoded, &key).unwrap();
        assert_eq!(restored.head, page.head);
        assert_eq!(restored.total, page.total);
        assert!(Cursor::decode(&encoded, &other).is_err());
        let mut changed = URL_SAFE_NO_PAD.decode(encoded).unwrap();
        changed[0] ^= 1;
        for invalid in ["", "a", &"A".repeat(513), &URL_SAFE_NO_PAD.encode(changed)] {
            assert!(Cursor::decode(invalid, &key).is_err());
        }
    }
}
