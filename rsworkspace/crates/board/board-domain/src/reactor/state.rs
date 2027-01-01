use std::{collections::BTreeMap, convert::Infallible};

use trogon_decider::{Evolve, StateSnapshot, Terminal, TerminalCheck};
use trogon_decider_runtime::{
    InvalidSnapshotTypeNameError, SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType,
    SnapshotTypeName,
};
use trogonai_board_coordination_proto::reactors::ReactorStateSnapshotPayloadError;

use super::{
    ReactorEventCase, ReactorEvolveError,
    proto::{lane_from_proto, lane_to_proto, outcome_from_proto, pending_from_issued},
    state_v1, v1,
    values::{Lane, Retry},
};

/// A reactor snapshot that does not hold a valid lane.
#[derive(Debug, thiserror::Error)]
pub enum ReactorSnapshotError {
    #[error(transparent)]
    Payload(#[from] ReactorStateSnapshotPayloadError),
    #[error(transparent)]
    Lane(#[from] ReactorEvolveError),
}

/// Every lane of one board reactor, by lane id.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReactorState {
    pub(super) lanes: BTreeMap<String, Lane>,
}

impl ReactorState {
    pub fn lane(&self, lane: &str) -> Lane {
        self.lanes.get(lane).cloned().unwrap_or_default()
    }

    /// Consumes the state into its lanes, for a reconcile that walks them.
    pub fn into_lanes(self) -> BTreeMap<String, Lane> {
        self.lanes
    }
}

impl Evolve<v1::ReactorEvent> for ReactorState {
    type Error = ReactorEvolveError;

    fn evolve(self, event: &v1::ReactorEvent) -> Result<Self, Self::Error> {
        let mut state = self;
        match event.event.as_ref() {
            Some(ReactorEventCase::Issued(issued)) => {
                let lane = state.lanes.entry(issued.lane.clone()).or_default();
                if lane.after.is_none() && !issued.after.is_empty() {
                    lane.after = Some(issued.after.clone());
                }
                lane.pending = Some(pending_from_issued(issued)?);
                lane.retry = None;
            }
            Some(ReactorEventCase::Settled(settled)) => {
                let lane = state.lanes.entry(settled.lane.clone()).or_default();
                lane.after = Some(settled.step.clone());
                lane.outcome = Some(outcome_from_proto(&settled.outcome)?);
                lane.pending = None;
                lane.retry = None;
            }
            Some(ReactorEventCase::Failed(failed)) => {
                let lane = state.lanes.entry(failed.lane.clone()).or_default();
                lane.pending = None;
                lane.retry = Some(Retry {
                    step: failed.step.clone(),
                    failures: failed.failures,
                    next_at_ms: failed.next_at_ms,
                });
            }
            None => return Err(ReactorEvolveError::Invalid("reactor event")),
        }
        Ok(state)
    }
}

impl Terminal for ReactorState {
    type Outcome = Infallible;

    fn terminal_outcome(_: TerminalCheck<Self>) -> Option<Self::Outcome> {
        None
    }
}

impl StateSnapshot for ReactorState {
    type Payload = Self;
}

impl AsRef<Self> for ReactorState {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl SnapshotType for ReactorState {
    type Error = InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
        <state_v1::ReactorStateSnapshot as SnapshotType>::snapshot_type()
    }
}

impl SnapshotPayloadEncode for ReactorState {
    type Error = Infallible;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        <state_v1::ReactorStateSnapshot as SnapshotPayloadEncode>::encode(&state_v1::ReactorStateSnapshot {
            lanes: self.lanes.iter().map(|(id, lane)| lane_to_proto(id, lane)).collect(),
        })
    }
}

impl SnapshotPayloadDecode for ReactorState {
    type Error = ReactorSnapshotError;

    fn decode(payload: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        let snapshot = <state_v1::ReactorStateSnapshot as SnapshotPayloadDecode>::decode(payload)?;
        let lanes = snapshot
            .lanes
            .iter()
            .map(|lane| Ok((lane.lane.clone(), lane_from_proto(lane)?)))
            .collect::<Result<_, ReactorEvolveError>>()?;
        Ok(Self { lanes })
    }
}
