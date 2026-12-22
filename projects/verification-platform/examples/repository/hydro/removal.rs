use std::sync::Mutex;
use std::time::Duration;

use hydro_lang::prelude::*;
use trogon_decider::Decider;
use trogon_scheduler_domain::domain::{
    Delivery, MessageContent, Schedule, ScheduleEventStatus, ScheduleHeaders, ScheduleId,
    ScheduleMessage,
};
use trogon_scheduler_domain::{
    CreateSchedule, CreateScheduleDecideError, PauseSchedule, PauseScheduleError, RemoveSchedule,
    ResumeSchedule, ResumeScheduleError, ScheduleState,
};
use trogonai_hydro_verification::{Command, Scheduler, client_orders};
use trogonai_proto::scheduler::schedules::{state_v1::StateValue, v1::ScheduleEvent};

use Command::{Create, Pause, Remove, Resume};
use StateValue::{
    STATE_VALUE_DELETED as Deleted, STATE_VALUE_PRESENT_DISABLED as Paused,
    STATE_VALUE_PRESENT_ENABLED as Enabled,
};

fn create(id: ScheduleId) -> CreateSchedule {
    CreateSchedule {
        id,
        catchup_window: None,
        status: ScheduleEventStatus::Scheduled,
        schedule: Schedule::every(Duration::from_secs(30)).unwrap(),
        delivery: Delivery::nats_event("scheduler.test").unwrap(),
        message: ScheduleMessage {
            content: MessageContent::json("{}"),
            headers: ScheduleHeaders::default(),
        },
    }
}

fn apply<C>(state: &mut ScheduleState, command: C) -> Result<(), C::DecideError>
where
    C: Decider<State = ScheduleState, Event = ScheduleEvent>,
{
    let decision = C::decide(state, &command)?;
    let (next, events) = decision.handle(state.clone(), &command).unwrap();
    assert_eq!(events.len(), 1);
    *state = next;
    Ok(())
}

#[derive(Clone, Copy)]
enum Transition {
    Production,
    RestoreOnRejectedResume,
}

fn check_order(
    commands: &[Command],
    transition: Transition,
) -> Result<(), (Command, StateValue, StateValue)> {
    let id: ScheduleId = uuid::Uuid::from_u128(1).into();
    let mut state = ScheduleState::default();
    apply(&mut state, create(id.clone())).unwrap();
    let initial = state.clone();
    let mut expected = Enabled;
    for &command in commands {
        // This oracle depends only on the input order, never on the observed state.
        expected = match (expected, command) {
            (Deleted, _) | (_, Remove) => Deleted,
            (Enabled, Pause) => Paused,
            (Paused, Resume) => Enabled,
            _ => panic!("unexpected client order"),
        };
        let before = state.clone();
        match command {
            Remove => apply(&mut state, RemoveSchedule::new(id.clone())).unwrap(),
            Pause => {
                let result = apply(&mut state, PauseSchedule::new(id.clone()));
                if expected == Deleted {
                    assert_eq!(
                        result,
                        Err(PauseScheduleError::ScheduleDeleted { id: id.clone() })
                    );
                    assert_eq!(state, before);
                } else {
                    result.unwrap();
                }
            }
            Resume => {
                let result = apply(&mut state, ResumeSchedule::new(id.clone()));
                if expected == Deleted {
                    assert_eq!(
                        result,
                        Err(ResumeScheduleError::ScheduleDeleted { id: id.clone() })
                    );
                    assert_eq!(state, before);
                    if matches!(transition, Transition::RestoreOnRejectedResume) {
                        state = initial.clone();
                    }
                } else {
                    result.unwrap();
                }
            }
            Create => {
                assert_eq!(
                    apply(&mut state, create(id.clone())),
                    Err(CreateScheduleDecideError::ScheduleDeleted { id: id.clone() })
                );
                assert_eq!(state, before);
            }
        }
        let observed = state
            .state
            .as_ref()
            .and_then(|value| value.as_known())
            .unwrap();
        if observed != expected {
            return Err((command, expected, observed));
        }
    }
    assert_eq!(expected, Deleted);
    Ok(())
}

fn explore(transition: Transition) -> (usize, usize) {
    let mut flow = FlowBuilder::new();
    let process = flow.process::<Scheduler>();
    let (left, pauses) = process.sim_input();
    let (right, removals) = process.sim_input();
    let output = client_orders(pauses, removals).sim_output();
    let outcomes = Mutex::new(Vec::new());
    let executions = flow.sim().exhaustive(async || {
        left.send_many([Pause, Resume]);
        right.send_many([Remove, Create]);
        let order: Vec<Command> = output.collect().await;
        let result = check_order(&order, transition);
        outcomes.lock().unwrap().push((order, result));
    });
    let outcomes = outcomes.into_inner().unwrap();
    let orders = [
        [Pause, Resume, Remove, Create],
        [Pause, Remove, Resume, Create],
        [Pause, Remove, Create, Resume],
        [Remove, Pause, Resume, Create],
        [Remove, Pause, Create, Resume],
        [Remove, Create, Pause, Resume],
    ];
    assert_eq!(executions, orders.len());
    assert_eq!(outcomes.len(), orders.len());
    let mut violations = 0;
    for order in orders {
        let (_, result) = outcomes.iter().find(|(seen, _)| *seen == order).unwrap();
        if let Err(mismatch) = result {
            assert_eq!(*mismatch, (Resume, Deleted, Enabled));
            assert_ne!(order[1], Resume);
            violations += 1;
        }
    }
    (executions, violations)
}

#[test]
fn removal_stays_terminal() {
    let (executions, violations) = explore(Transition::Production);
    assert_eq!(violations, 0);
    eprintln!("removal: {executions} Hydro executions of production deciders");
}

#[test]
fn resurrection_is_detected() {
    let (executions, violations) = explore(Transition::RestoreOnRejectedResume);
    assert_eq!(violations, 5);
    eprintln!("resurrection control: {executions} Hydro executions");
}
