use std::collections::BTreeSet;

use trogon_decider::{DecisionError, Evolve};
use trogon_decider_testing::evaluate_decision;
use trogonai_board_threads_proto::threads::v1::TaskOutputIntent;

use super::CompleteTaskWithOutputs;
use crate::task::TaskCommand;
use crate::thread::{Content, Labels, ThreadAction, ThreadCommand, ThreadError, ThreadState, ThreadWrite};

fn command(action: ThreadAction) -> ThreadCommand {
    ThreadCommand {
        actor_profile: None,
        actor_is_workload: false,
        can_write_locked: false,
        thread_id: "thr_1".into(),
        actor: "ada".into(),
        idempotency_key: None,
        action,
    }
}

fn claimed() -> ThreadState {
    let mut state = ThreadState::default();
    for action in [
        ThreadAction::CreateTask {
            assignee: None,
            channel: "dev".into(),
            content: Content {
                markdown: "build".into(),
                ..Default::default()
            },
            labels: Labels::new(),
            needs: BTreeSet::new(),
        },
        ThreadAction::Task {
            command: TaskCommand::Claim { lease_ms: 100 },
            now_ms: 10,
        },
    ] {
        for event in state
            .decide(&ThreadWrite::new(&command(action), true).unwrap())
            .unwrap()
        {
            state = state.evolve(&event).unwrap();
        }
    }
    state
}

fn intent() -> TaskOutputIntent {
    TaskOutputIntent {
        issue_id: "iss_issue".into(),
        created_at_ms: 20,
        ..Default::default()
    }
}

#[test]
fn completion_carries_the_output_intent() {
    let cmd = command(ThreadAction::Task {
        command: TaskCommand::Complete { epoch: 1 },
        now_ms: 20,
    });
    let completion = CompleteTaskWithOutputs::new(&cmd, intent()).unwrap();
    let (_, events) = evaluate_decision(claimed(), &completion).unwrap();
    let mut events = events.into_vec();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].completed_mut().unwrap().outputs.as_option(), Some(&intent()));
}

#[test]
fn only_a_task_completion_carries_outputs() {
    let cmd = command(ThreadAction::Task {
        command: TaskCommand::Release { epoch: 1 },
        now_ms: 20,
    });
    let release = CompleteTaskWithOutputs::new(&cmd, intent());
    assert!(matches!(release, Err(ThreadError::Invalid("task completion command"))));
}

#[test]
fn a_stale_epoch_is_rejected_by_the_thread() {
    let cmd = command(ThreadAction::Task {
        command: TaskCommand::Complete { epoch: 2 },
        now_ms: 20,
    });
    let stale = CompleteTaskWithOutputs::new(&cmd, intent()).unwrap();
    assert!(matches!(
        evaluate_decision(claimed(), &stale),
        Err(DecisionError::Rejected(ThreadError::Task(_)))
    ));
}

#[test]
fn a_reply_and_completion_are_one_decision_only_for_the_live_holder() {
    let state = claimed();
    let finish = |now_ms| {
        command(ThreadAction::Task {
            command: TaskCommand::CompleteWithReply {
                epoch: 1,
                id: "msg_answer".into(),
                markdown: "done".into(),
            },
            now_ms,
        })
    };
    let mut other = finish(109);
    other.actor = "bea".into();
    let mut wrong_kind = finish(109);
    wrong_kind.actor_is_workload = true;
    // The expiry event need not have run yet.
    for stale in [other, wrong_kind, finish(110)] {
        assert_eq!(
            state.decide(&ThreadWrite::new(&stale, true).unwrap()),
            Err(ThreadError::Task(crate::task::TaskError::StaleLease))
        );
    }

    let (completed, events) = evaluate_decision(state, &ThreadWrite::new(&finish(109), true).unwrap()).unwrap();
    let events = events.into_vec();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].message().unwrap().id, "msg_answer");
    assert_eq!(events[1].change.kind(), "task.completed");
    assert_eq!(completed.message("msg_answer").unwrap().author, "ada");
    assert_eq!(completed.task().unwrap().completion.as_option().unwrap().epoch, 1);
}
