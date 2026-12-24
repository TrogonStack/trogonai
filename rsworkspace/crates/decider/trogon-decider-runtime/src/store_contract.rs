//! A store must preserve a whole decision, even when another writer wins.
//! Only full reads have to cover the complete suffix through the returned position.

use std::convert::Infallible;

use uuid::Uuid;

use crate::{
    AppendFailure, AppendStreamRequest, Event, EventId, Headers, InvalidSnapshotTypeNameError, ReadFrom,
    ReadSnapshotRequest, ReadStreamRequest, ReadStreamResponse, Snapshot, SnapshotPayloadData, SnapshotPayloadDecode,
    SnapshotPayloadEncode, SnapshotRead, SnapshotType, SnapshotTypeName, SnapshotWrite, StreamAppend, StreamEvent,
    StreamPosition, StreamRead, StreamWritePrecondition, WriteSnapshotRequest,
};

/// The order-sensitive fold of the fixture's single-byte events.
#[derive(Debug, Clone, PartialEq)]
pub struct RecordedOrder(Vec<u8>);

impl SnapshotPayloadEncode for RecordedOrder {
    type Error = Infallible;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        Ok(self.0.clone())
    }
}

impl SnapshotPayloadDecode for RecordedOrder {
    type Error = Infallible;

    fn decode(payload: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        Ok(Self(payload.payload.to_vec()))
    }
}

impl SnapshotType for RecordedOrder {
    type Error = InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
        SnapshotTypeName::new("test.store.v1.RecordedOrder")
    }
}

impl RecordedOrder {
    fn replay(mut self, events: &[StreamEvent]) -> Self {
        for event in events {
            self.0.extend_from_slice(&event.event.content);
        }
        self
    }
}

fn batch(labels: &[u8]) -> Vec<Event> {
    labels
        .iter()
        .map(|&label| Event {
            id: EventId::new(Uuid::from_u128(u128::from(label) + 1)),
            r#type: "test.store.v1.Appended".to_owned(),
            content: vec![label],
            headers: Headers::from_entries([("source", "contract")]).unwrap(),
        })
        .collect()
}

async fn append<S: StreamAppend<str>>(
    store: &S,
    stream_id: &str,
    guard: StreamWritePrecondition,
    labels: &[u8],
) -> Result<StreamPosition, AppendFailure> {
    store
        .append_stream(AppendStreamRequest {
            stream_id,
            stream_write_precondition: guard,
            events: batch(labels),
        })
        .await
        .map(|response| response.stream_position)
        .map_err(|error| store.classify_append_failure(&error))
}

async fn read<S: StreamRead<str>>(store: &S, stream_id: &str, from: ReadFrom) -> ReadStreamResponse {
    let response = store.read_stream(ReadStreamRequest { stream_id, from }).await.unwrap();
    assert!(response.events.iter().all(|e| e.stream_id == stream_id));
    assert!(
        response
            .events
            .windows(2)
            .all(|pair| pair[0].stream_position < pair[1].stream_position)
    );
    response
}

fn assert_read(response: &ReadStreamResponse, position: Option<StreamPosition>, expected: &[Event]) {
    assert_eq!(response.current_position, position);
    assert_eq!(response.events.len(), expected.len(), "incomplete or extra events");
    for (actual, expected) in response.events.iter().zip(expected) {
        assert_eq!(&actual.event, expected);
    }
    if let Some(last) = response.events.last() {
        assert_eq!(Some(last.stream_position), position);
    }
}

fn assert_suffix(read: &ReadStreamResponse, full: &ReadStreamResponse, start: usize) {
    assert_eq!(read.current_position, full.current_position);
    let suffix = &full.events[start..];
    assert_eq!(read.events.len(), suffix.len(), "incomplete or extra suffix");
    for (event, expected) in read.events.iter().zip(suffix) {
        assert_eq!(event.stream_position, expected.stream_position);
        assert_eq!(event.event, expected.event);
    }
}

/// Observations for checking the contested append against the protocol model.
pub struct StoreRace {
    /// Whether the first of the competing requests received the commit acknowledgement.
    pub first_won: bool,
    /// Retained event labels after both writers settled.
    pub history: Vec<u8>,
    /// Event labels returned strictly after the stored snapshot.
    pub suffix: Vec<u8>,
}

/// Runs the same retained-stream obligations against any fresh, isolated store.
/// The fixture uses logical streams `primary` and `other` and unique event IDs.
///
/// # Panics
///
/// Panics on an unexpected store error or contract violation.
pub async fn assert_store_contract<S>(store: &S) -> StoreRace
where
    S: StreamRead<str> + StreamAppend<str> + SnapshotRead<RecordedOrder, str> + SnapshotWrite<RecordedOrder, str>,
{
    let id = "primary";
    let conflict = Err(AppendFailure::WriteConflict);
    assert_eq!(
        append(store, id, StreamWritePrecondition::StreamExists, &[8]).await,
        conflict
    );
    assert_read(&read(store, id, ReadFrom::Beginning).await, None, &[]);
    let start = append(store, id, StreamWritePrecondition::NoStream, &[0])
        .await
        .unwrap();
    let initial = read(store, id, ReadFrom::Beginning).await;
    assert_read(&initial, Some(start), &batch(&[0]));
    let snapshot = Snapshot::new(start, RecordedOrder(Vec::new()).replay(&initial.events));
    store
        .write_snapshot(WriteSnapshotRequest {
            snapshot_id: id,
            snapshot: snapshot.clone(),
        })
        .await
        .unwrap();

    // JetStream allocates global sequences. Another subject must not invalidate this guard.
    let other = append(store, "other", StreamWritePrecondition::Any, &[9])
        .await
        .unwrap();
    assert_eq!(
        append(store, id, StreamWritePrecondition::NoStream, &[5, 6]).await,
        conflict
    );
    let guard = StreamWritePrecondition::At(start);
    let (left, right, concurrent) = futures::join!(
        append(store, id, guard, &[1, 2]),
        append(store, id, guard, &[3, 4]),
        read(store, id, ReadFrom::Beginning),
    );
    let (end, labels, first_won) = match (left, right) {
        (Ok(p), Err(AppendFailure::WriteConflict)) => (p, [0, 1, 2], true),
        (Err(AppendFailure::WriteConflict), Ok(p)) => (p, [0, 3, 4], false),
        other => panic!("expected one committed batch and one conflict, got {other:?}"),
    };
    assert!(end > start);
    assert_eq!(append(store, id, guard, &[7]).await, conflict);
    let history = read(store, id, ReadFrom::Beginning).await;
    let expected = batch(&labels);
    assert_read(&history, Some(end), &expected);
    assert_eq!(history.events[0].stream_position, start);
    if concurrent.current_position == Some(start) {
        assert_suffix(&concurrent, &initial, 0);
    } else {
        assert_suffix(&concurrent, &history, 0);
    }
    assert_read(
        &read(store, "other", ReadFrom::Beginning).await,
        Some(other),
        &batch(&[9]),
    );

    // Re-read every cut, including the middle of the winning batch and the empty tail.
    for (index, event) in history.events.iter().enumerate() {
        let inclusive = read(store, id, ReadFrom::Position(event.stream_position)).await;
        assert_suffix(&inclusive, &history, index);
        let after = read(store, id, ReadFrom::after(event.stream_position).unwrap()).await;
        assert_suffix(&after, &history, index + 1);
    }

    let saved = store
        .read_snapshot(ReadSnapshotRequest { snapshot_id: id })
        .await
        .unwrap()
        .snapshot
        .unwrap();
    assert_eq!(saved, snapshot);
    let suffix = read(store, id, ReadFrom::after(saved.position).unwrap()).await;
    assert_suffix(&suffix, &history, 1);
    let replayed = RecordedOrder(Vec::new()).replay(&history.events);
    assert_eq!(saved.payload.replay(&suffix.events), replayed);
    StoreRace {
        first_won,
        history: replayed.0,
        suffix: RecordedOrder(Vec::new()).replay(&suffix.events).0,
    }
}

#[cfg(test)]
mod tests;
