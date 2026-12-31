//! The exported descriptor must preserve the policies native command execution uses.

use std::convert::Infallible;

use buffa::Message as _;
use trogon_decider::{
    Decider, Decision, EventData, EventDecode, EventEncode, EventType, Evolve, SnapshotCadence, StateSnapshot,
    WritePrecondition,
};
use trogon_decider_guest_sdk::export_decider;
use trogonai_scheduler_proto::{
    CREATE_SCHEDULE_TYPE_URL, PAUSE_SCHEDULE_TYPE_URL, REMOVE_SCHEDULE_TYPE_URL, RESUME_SCHEDULE_TYPE_URL, v1,
};

use __trogon_decider_bindings::{
    CommandEnvelope, DecideError, EvolveError, Guest, GuestSession, SnapshotPolicy, SnapshotRestoreError,
    WritePrecondition as GuestWritePrecondition,
};

trait Declaration {
    const WRITE_PRECONDITION: WritePrecondition;
    const SNAPSHOT_CADENCE: SnapshotCadence;

    fn schedule_id(&self) -> &str;
}

macro_rules! declaration {
    ($proto:ty, $precondition:expr, $cadence:expr) => {
        impl Declaration for $proto {
            const WRITE_PRECONDITION: WritePrecondition = $precondition;
            const SNAPSHOT_CADENCE: SnapshotCadence = $cadence;

            fn schedule_id(&self) -> &str {
                &self.schedule_id
            }
        }
    };
}

declaration!(v1::CreateSchedule, WritePrecondition::NoStream, SnapshotCadence::Never);
declaration!(
    v1::PauseSchedule,
    WritePrecondition::StreamUnchanged,
    SnapshotCadence::every_events(17)
);
declaration!(
    v1::ResumeSchedule,
    WritePrecondition::StreamExists,
    SnapshotCadence::every_events(1)
);
declaration!(
    v1::RemoveSchedule,
    WritePrecondition::Any,
    SnapshotCadence::every_events(u64::MAX)
);

struct DeclaredCommand<P>(P);

impl<P> From<P> for DeclaredCommand<P> {
    fn from(value: P) -> Self {
        Self(value)
    }
}

struct PausedEvent(v1::SchedulePaused);

#[derive(Debug, thiserror::Error)]
#[error("fixture failure")]
struct FixtureError;

#[derive(Debug, PartialEq)]
struct DeclaredState(v1::SchedulePaused);

impl Default for DeclaredState {
    fn default() -> Self {
        Self(v1::SchedulePaused {
            schedule_id: "initial".to_string(),
        })
    }
}

impl Evolve<PausedEvent> for DeclaredState {
    type Error = FixtureError;

    fn evolve(self, event: &PausedEvent) -> Result<Self, Self::Error> {
        if event.0.schedule_id == "fail-transition" {
            return Err(FixtureError);
        }
        Ok(Self(event.0.clone()))
    }
}

impl trogon_decider::Terminal for DeclaredState {
    type Outcome = std::convert::Infallible;

    fn terminal_outcome(&self) -> Option<&Self::Outcome> {
        None
    }
}

impl StateSnapshot for DeclaredState {
    type Payload = v1::SchedulePaused;
}

impl From<v1::SchedulePaused> for DeclaredState {
    fn from(payload: v1::SchedulePaused) -> Self {
        Self(payload)
    }
}

impl AsRef<v1::SchedulePaused> for DeclaredState {
    fn as_ref(&self) -> &v1::SchedulePaused {
        &self.0
    }
}

impl EventEncode for PausedEvent {
    type Error = FixtureError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        if self.0.schedule_id == "fail-encoding" {
            return Err(FixtureError);
        }
        Ok(self.0.encode_to_vec())
    }
}

impl EventType for PausedEvent {
    type Error = Infallible;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        Ok("trogonai.scheduler.schedules.v1.SchedulePaused")
    }
}

impl EventDecode for PausedEvent {
    type Error = buffa::DecodeError;

    fn decode(event: EventData<'_>) -> Result<Option<Self>, Self::Error> {
        if event.event_type != "trogonai.scheduler.schedules.v1.SchedulePaused" {
            return Ok(None);
        }
        v1::SchedulePaused::decode_from_slice(event.payload).map(|event| Some(Self(event)))
    }
}

impl<P: Declaration + 'static> Decider for DeclaredCommand<P> {
    type StreamId = str;
    type State = DeclaredState;
    type Event = PausedEvent;
    type DecideError = FixtureError;
    const WRITE_PRECONDITION: WritePrecondition = P::WRITE_PRECONDITION;
    const SNAPSHOT_CADENCE: SnapshotCadence = P::SNAPSHOT_CADENCE;

    fn stream_id(&self) -> &str {
        self.0.schedule_id()
    }

    fn decide(
        _state: trogon_decider::Active<Self::State>,
        command: &Self,
    ) -> Result<Decision<Self>, Self::DecideError> {
        let event = PausedEvent(v1::SchedulePaused {
            schedule_id: command.0.schedule_id().to_string(),
        });
        match command.0.schedule_id() {
            "reject" => Err(FixtureError),
            "reject-second-step" => Decision::<Self>::act()
                .execute(move |_, _| Decision::<Self>::event(event))
                .execute(|_, _| Err::<Decision<Self>, _>(FixtureError))
                .into(),
            _ => Ok(Decision::event(event)),
        }
    }
}

export_decider!(
    DeclaredCommand<v1::CreateSchedule> {
        type_url = CREATE_SCHEDULE_TYPE_URL,
        proto = v1::CreateSchedule,
        module = "fixture.policies",
        version = "0.1.0",
        state_schema_version = "fixture-state/v1",
    },
    DeclaredCommand<v1::PauseSchedule> {
        type_url = PAUSE_SCHEDULE_TYPE_URL,
        proto = v1::PauseSchedule,
        module = "fixture.policies",
        version = "0.1.0",
        state_schema_version = "fixture-state/v1",
    },
    DeclaredCommand<v1::ResumeSchedule> {
        type_url = RESUME_SCHEDULE_TYPE_URL,
        proto = v1::ResumeSchedule,
        module = "fixture.policies",
        version = "0.1.0",
        state_schema_version = "fixture-state/v1",
    },
    DeclaredCommand<v1::RemoveSchedule> {
        type_url = REMOVE_SCHEDULE_TYPE_URL,
        proto = v1::RemoveSchedule,
        module = "fixture.policies",
        version = "0.1.0",
        state_schema_version = "fixture-state/v1",
    },
);

fn pause(id: &str) -> CommandEnvelope {
    CommandEnvelope {
        type_: PAUSE_SCHEDULE_TYPE_URL.to_string(),
        payload: v1::PauseSchedule {
            schedule_id: id.to_string(),
        }
        .encode_to_vec(),
    }
}

fn assert_failed_session(session: &Session) {
    assert_eq!(session.snapshot(), None);
    assert!(matches!(
        session.decide(pause("next")),
        Err(DecideError::Faulted(error)) if error.code == "invalid-session"
    ));
    assert!(matches!(
        session.evolve(Vec::new()),
        Err(EvolveError::InvalidSession(_))
    ));
    assert_eq!(session.snapshot(), None);
}

#[test]
fn a_failed_replay_discards_the_entire_attempt() -> Result<(), Box<dyn std::error::Error>> {
    let mut batch = Session::new(None)?.decide(pause("accepted"))?;
    batch.push(__trogon_decider_bindings::AnyEnvelope {
        type_: batch[0].type_.clone(),
        payload: vec![0xff],
    });
    let session = Session::new(None)?;
    assert!(matches!(session.evolve(batch), Err(EvolveError::DecodeFailed(_))));
    assert_failed_session(&session);
    Ok(())
}

#[test]
fn invalid_transitions_identify_recorded_history_or_proposed_events() -> Result<(), SnapshotRestoreError> {
    let session = Session::new(None)?;
    let event = __trogon_decider_bindings::AnyEnvelope {
        type_: "trogonai.scheduler.schedules.v1.SchedulePaused".into(),
        payload: v1::SchedulePaused {
            schedule_id: "fail-transition".into(),
        }
        .encode_to_vec(),
    };
    assert!(matches!(
        session.evolve(vec![event]),
        Err(EvolveError::InvalidTransition(error)) if error.details == [("cause.0".into(), "fixture failure".into())]
    ));
    assert_failed_session(&session);

    let session = Session::new(None)?;
    assert!(matches!(
        session.decide(pause("fail-transition")),
        Err(DecideError::Faulted(error)) if error.code == "evolve-failed"
    ));
    assert_failed_session(&session);
    Ok(())
}

#[test]
fn a_failed_decision_act_or_encoding_leaves_no_reusable_state() -> Result<(), SnapshotRestoreError> {
    for id in ["reject", "reject-second-step"] {
        let session = Session::new(None)?;
        assert!(matches!(session.decide(pause(id)), Err(DecideError::Rejected(_))));
        assert_failed_session(&session);
    }
    let session = Session::new(None)?;
    assert!(matches!(
        session.decide(pause("fail-encoding")),
        Err(DecideError::Faulted(error)) if error.code == "encode-failed"
    ));
    assert_failed_session(&session);
    Ok(())
}

#[test]
fn exported_session_restores_and_encodes_state_payload() -> Result<(), SnapshotRestoreError> {
    let initial = Session::new(None)?;
    let snapshot = trogon_decider_guest_sdk::encode_current_state(&DeclaredState::default(), "fixture-state/v1");
    assert_eq!(initial.snapshot(), Some(snapshot.clone()));
    let restored = Session::new(Some(snapshot.clone()))?;
    assert_eq!(restored.snapshot(), Some(snapshot));

    let empty_payload_frame = b"\x0a\x10fixture-state/v1\x12\x00".to_vec();
    let empty_state_snapshot =
        trogon_decider_guest_sdk::encode_current(&v1::SchedulePaused::default(), "fixture-state/v1");
    assert_ne!(initial.snapshot(), Some(empty_state_snapshot.clone()));
    assert_eq!(
        Session::new(Some(empty_payload_frame))?.snapshot(),
        Some(empty_state_snapshot)
    );

    let state = DeclaredState(v1::SchedulePaused {
        schedule_id: "restored".to_string(),
    });
    let snapshot = trogon_decider_guest_sdk::encode_current_state(&state, "fixture-state/v1");
    assert_eq!(Session::new(Some(snapshot.clone()))?.snapshot(), Some(snapshot));
    Ok(())
}

#[test]
fn exported_descriptor_preserves_each_commands_concurrency_and_snapshot_policy() {
    let descriptor = Component::descriptor();
    let expected = [
        (
            CREATE_SCHEDULE_TYPE_URL,
            <DeclaredCommand<v1::CreateSchedule> as Decider>::SNAPSHOT_CADENCE,
        ),
        (
            PAUSE_SCHEDULE_TYPE_URL,
            <DeclaredCommand<v1::PauseSchedule> as Decider>::SNAPSHOT_CADENCE,
        ),
        (
            RESUME_SCHEDULE_TYPE_URL,
            <DeclaredCommand<v1::ResumeSchedule> as Decider>::SNAPSHOT_CADENCE,
        ),
        (
            REMOVE_SCHEDULE_TYPE_URL,
            <DeclaredCommand<v1::RemoveSchedule> as Decider>::SNAPSHOT_CADENCE,
        ),
    ];
    assert_eq!(descriptor.commands.len(), expected.len());
    assert!(matches!(
        descriptor.commands[0].write_precondition,
        GuestWritePrecondition::NoStream
    ));
    assert!(matches!(
        descriptor.commands[1].write_precondition,
        GuestWritePrecondition::StreamUnchanged
    ));
    assert!(matches!(
        descriptor.commands[2].write_precondition,
        GuestWritePrecondition::StreamExists
    ));
    assert!(matches!(
        descriptor.commands[3].write_precondition,
        GuestWritePrecondition::Any
    ));
    for (command, (type_url, cadence)) in descriptor.commands.iter().zip(expected) {
        assert_eq!(command.command_type, type_url);
        let frequency = match command.snapshot_policy {
            SnapshotPolicy::NoSnapshot => None,
            SnapshotPolicy::Frequency(frequency) => Some(frequency),
        };
        assert_eq!(frequency, cadence.frequency().map(std::num::NonZeroU64::get));
    }
}
