use anyhow::{Context, Result};
use async_nats::jetstream::stream::RawMessageErrorKind;
use board_domain::issue_relationships::{IssueGraph, RelationshipEvent};
use trogon_decider::{EventData, EventDecode, Evolve};
use trogon_decider_nats::record_stream_message;
use trogon_decider_runtime::{
    SnapshotPayloadEncode, SnapshotType, StreamPosition,
    snapshot::{EncodedSnapshot, decode_snapshot},
};
use trogonai_proto::board::relationships::state_v1;

use crate::Store;
use crate::relationship_scope::{IssueRef, map_references};

mod constants;
mod feed;
mod guarded;
use constants::{FILTER, SNAPSHOT};
pub(crate) use feed::{FeedError, publish_guarded};
pub(crate) use guarded::Guarded;

fn cached_graph(value: &[u8], head: u64) -> Option<(u64, IssueGraph)> {
    let (cursor, state) = match EncodedSnapshot::from_bytes(value) {
        Ok(encoded) => {
            let snapshot = decode_snapshot::<state_v1::IssueGraphSnapshot>(encoded).ok()?;
            (snapshot.position.as_u64(), snapshot.payload)
        }
        Err(_) => {
            let legacy: crate::legacy_projection::LegacyProjection<state_v1::IssueGraphSnapshot> =
                serde_json::from_slice(value).ok()?;
            (legacy.cursor, legacy.state)
        }
    };
    if cursor > head {
        return None;
    }
    let graph = IssueGraph::from(state);
    if !graph.has_consistent_hierarchy() {
        return None;
    }
    Some((cursor, graph))
}

impl Store {
    pub(crate) async fn tenant_graph(&self, head: u64) -> Result<IssueGraph> {
        Ok(self.tenant_graph_at(head).await?.1)
    }

    pub(crate) async fn tenant_graph_at(&self, head: u64) -> Result<(u64, IssueGraph)> {
        let cached = self.snapshots.entry(SNAPSHOT).await?;
        let expected = cached.as_ref().map_or(0, |entry| entry.revision);
        let (mut cursor, mut graph) = cached
            .as_ref()
            .and_then(|entry| cached_graph(&entry.value, head))
            .unwrap_or_default();
        let mut replayed = 0;
        while cursor < head {
            let record = match self.stream.get_first_raw_message_by_subject(FILTER, cursor + 1).await {
                Ok(message) if message.sequence <= head => message,
                Ok(_) => break,
                Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => break,
                Err(error) => return Err(error.into()),
            };
            cursor = record.sequence;
            let board = record
                .subject
                .split('.')
                .nth(4)
                .context("relationship subject missing board")?
                .to_owned();
            let record = record_stream_message(record, board.as_str())?;
            if let Some(mut change) =
                RelationshipEvent::decode(EventData::new(&record.event.r#type, &record.event.content))?.into_decoded()
            {
                map_references(&mut change, |id| Ok(IssueRef::parse(&board, id)?.qualified()))?;
                graph = graph.evolve(&change)?;
            }
            replayed += 1;
        }
        if replayed >= 32 {
            let snapshot_type = state_v1::IssueGraphSnapshot::snapshot_type()?;
            let payload = SnapshotPayloadEncode::encode(&graph)?;
            let position = StreamPosition::try_new(cursor)?;
            let value = EncodedSnapshot::new(snapshot_type.as_str(), position, payload).into_bytes()?;
            let _ = self.snapshots.update(SNAPSHOT, value.into(), expected).await;
        }
        Ok((cursor, graph))
    }
}

#[cfg(test)]
mod tests;
