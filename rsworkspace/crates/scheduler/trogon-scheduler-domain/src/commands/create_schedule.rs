use buffa::MessageField;
use trogon_decider::{Decider, Decision, WritePrecondition};
use trogonai_proto::convert::{DurationConversionError, duration_from_std};
use trogonai_proto::scheduler::schedules::{state_v1, v1};

use super::domain::{
    CatchupWindow, Delivery, MessageEnvelope, Schedule, ScheduleEventDelivery, ScheduleEventSchedule,
    ScheduleEventStatus, ScheduleId, ScheduleMessage,
};

#[derive(Debug, Clone)]
pub struct CreateSchedule {
    pub id: ScheduleId,
    pub status: ScheduleEventStatus,
    pub schedule: Schedule,
    pub catchup_window: Option<CatchupWindow>,
    pub delivery: Delivery,
    pub message: ScheduleMessage,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CreateScheduleDecideError {
    #[error("schedule '{id}' already exists")]
    AlreadyExists { id: ScheduleId },
    #[error("schedule '{id}' was deleted")]
    ScheduleDeleted { id: ScheduleId },
    #[error("schedule duration is invalid: {source}")]
    DurationConversion {
        #[source]
        source: DurationConversionError,
    },
    #[error("state value is missing")]
    MissingStateValue,
    #[error("unknown state value: {value}")]
    UnknownStateValue { value: i32 },
}

impl Decider for CreateSchedule {
    type StreamId = ScheduleId;
    type State = super::state::ScheduleState;
    type Event = v1::ScheduleEvent;
    type DecideError = CreateScheduleDecideError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::NoStream;

    fn stream_id(&self) -> &Self::StreamId {
        &self.id
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let Some(value) = state.state.as_ref() else {
            return Err(CreateScheduleDecideError::MissingStateValue);
        };
        let Some(current_state) = value.as_known() else {
            return Err(CreateScheduleDecideError::UnknownStateValue { value: value.to_i32() });
        };
        match current_state {
            state_v1::StateValue::STATE_VALUE_MISSING => {
                let mut schedule = v1::Schedule::try_from(&ScheduleEventSchedule::from(&command.schedule))
                    .map_err(|source| CreateScheduleDecideError::DurationConversion { source })?;
                schedule.catchup_window = command
                    .catchup_window
                    .map(|window| duration_from_std(window.as_duration()))
                    .transpose()
                    .map_err(|source| CreateScheduleDecideError::DurationConversion { source })?
                    .into();
                let delivery = ScheduleEventDelivery::from(&command.delivery);

                Ok(Decision::event(v1::ScheduleEvent {
                    event: Some(
                        v1::ScheduleCreated {
                            schedule_id: command.id.to_string(),
                            status: MessageField::some(v1::ScheduleStatus::from(command.status)),
                            schedule: MessageField::some(schedule),
                            delivery: MessageField::some(
                                v1::Delivery::try_from(&delivery)
                                    .map_err(|source| CreateScheduleDecideError::DurationConversion { source })?,
                            ),
                            message: MessageField::some(v1::Message::from(&MessageEnvelope::from(&command.message))),
                        }
                        .into(),
                    ),
                }))
            }
            state_v1::StateValue::STATE_VALUE_PRESENT_ENABLED | state_v1::StateValue::STATE_VALUE_PRESENT_DISABLED => {
                Err(CreateScheduleDecideError::AlreadyExists { id: command.id.clone() })
            }
            state_v1::StateValue::STATE_VALUE_DELETED => {
                Err(CreateScheduleDecideError::ScheduleDeleted { id: command.id.clone() })
            }
            state_v1::StateValue::STATE_VALUE_UNSPECIFIED => {
                Err(CreateScheduleDecideError::UnknownStateValue { value: 0 })
            }
        }
    }
}

#[cfg(test)]
mod tests;
