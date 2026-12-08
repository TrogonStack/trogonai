//! Decoder for journal entries written as JSON before the journal moved onto
//! the decider runtime. Those entries carry no event type header.

use serde::{Deserialize, Serialize};
use trogonai_proto::board::pull_watchers::{PullWatcherEventCase, v1};

use super::{
    proto::{
        event, inbox_change_to_proto, inbox_event_to_proto, match_change_to_proto, pending_to_proto,
        registration_to_proto,
    },
    values::{InboxChange, InboxEvent, MatchChange, Pending, Registration},
};

/// The JSON journal entry format, kept so stored entries still replay.
#[derive(Debug, Deserialize, Serialize)]
pub enum LegacyEntry {
    Registered(Box<Registration>),
    Scanned { through: u64, matches: Vec<Pending> },
    Changed(Vec<MatchChange>),
    WakeReserved { next_ms: u64 },
    InboxReceived(Vec<InboxEvent>),
    InboxChanged(Vec<InboxChange>),
}

impl LegacyEntry {
    pub fn decode(payload: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(payload)
    }

    pub fn into_event(self) -> v1::PullWatcherEvent {
        event(match self {
            Self::Registered(registration) => PullWatcherEventCase::Registered(Box::new(v1::Registered {
                registration: registration_to_proto(&registration).into(),
            })),
            Self::Scanned { through, matches } => PullWatcherEventCase::Scanned(Box::new(v1::Scanned {
                through,
                matches: matches.iter().map(pending_to_proto).collect(),
            })),
            Self::Changed(changes) => PullWatcherEventCase::MatchesChanged(Box::new(v1::MatchesChanged {
                changes: changes.iter().map(match_change_to_proto).collect(),
            })),
            Self::WakeReserved { next_ms } => {
                PullWatcherEventCase::WakeReserved(Box::new(v1::WakeReserved { next_ms }))
            }
            Self::InboxReceived(events) => PullWatcherEventCase::InboxReceived(Box::new(v1::InboxReceived {
                events: events.iter().map(inbox_event_to_proto).collect(),
            })),
            Self::InboxChanged(changes) => PullWatcherEventCase::InboxChanged(Box::new(v1::InboxChanged {
                changes: changes.iter().map(inbox_change_to_proto).collect(),
            })),
        })
    }
}
