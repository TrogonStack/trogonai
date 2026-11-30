use std::error::Error;
use std::time::Duration;

use serde_json::json;
use tokio::sync::mpsc;

use super::*;
use crate::stdin_deadlines::StdinDeadlines;

fn id() -> ExecutionId {
    ExecutionId::new("exec-1")
}

fn request(seq: u64) -> Result<WriteStdinRequest, Box<dyn Error>> {
    Ok(serde_json::from_value(json!({
        "lease_id": "01J0",
        "execution_id": id().as_str(),
        "seq": seq,
        "data": [120],
        "eof": false,
    }))?)
}

async fn register(registry: &ExecRegistry, execution: Execution) {
    registry.executions.lock().await.insert(id(), Arc::new(execution));
}

fn quick() -> StdinDeadlines {
    StdinDeadlines {
        accept: Duration::from_millis(50),
        started: Duration::from_millis(50),
    }
}

#[tokio::test]
async fn occupied_command_slots_return_a_typed_refusal() -> Result<(), Box<dyn Error>> {
    let registry = ExecRegistry::new();
    let _reserved = registry.slots.clone().acquire_many_owned(COMMAND_LIMIT as u32).await?;
    let request = serde_json::from_value(json!({"lease_id":"lease","command":["/bin/true"],"timeout_seconds":5}))?;
    let binding = LeaseBinding {
        lease_id: trogon_sandbox_contract::LeaseId::new("lease"),
        env: Default::default(),
        working_dir: None,
        exposed_port: None,
    };
    let mut frames = registry.run(request, binding).await;
    assert!(matches!(
        frames.recv().await,
        Some(ExecFrame::Response(RunCommandResponse::Denied(
            LeaseError::CommandConcurrencyLimit { limit: COMMAND_LIMIT }
        )))
    ));
    Ok(())
}

#[tokio::test]
async fn killing_an_execution_whose_owner_is_gone_is_already_completed() {
    let registry = ExecRegistry::new();
    let (kill, receiver) = mpsc::channel(1);
    drop(receiver);
    register(
        &registry,
        Execution {
            state: Mutex::new(ExecutionState::Running),
            kill,
            stdin: None,
        },
    )
    .await;
    assert_eq!(
        registry.kill(&id(), UnixSignal::Kill).await,
        KillCommandResponse::AlreadyCompleted
    );
}

#[tokio::test]
async fn a_write_nobody_accepts_is_backpressure() -> Result<(), Box<dyn Error>> {
    let registry = ExecRegistry::new();
    let (kill, _kills) = mpsc::channel(1);
    let (handle, _ops) = StdinHandle::channel_with(1, quick());
    register(
        &registry,
        Execution {
            state: Mutex::new(ExecutionState::Running),
            kill,
            stdin: Some(handle),
        },
    )
    .await;
    let answer = registry.write_stdin(&request(0)?).await;
    assert!(
        matches!(answer, WriteStdinResponse::Backpressure { .. }),
        "got {answer:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_write_to_a_vanished_writer_breaks_stdin_for_good() -> Result<(), Box<dyn Error>> {
    let registry = ExecRegistry::new();
    let (kill, _kills) = mpsc::channel(1);
    let (handle, ops) = StdinHandle::channel_with(1, quick());
    drop(ops);
    register(
        &registry,
        Execution {
            state: Mutex::new(ExecutionState::Running),
            kill,
            stdin: Some(handle),
        },
    )
    .await;
    assert_eq!(
        registry.write_stdin(&request(0)?).await,
        WriteStdinResponse::StdinClosed
    );
    assert_eq!(
        registry.write_stdin(&request(1)?).await,
        WriteStdinResponse::StdinClosed
    );
    Ok(())
}

/// After its loop ends, `supervise` still owns the kill receiver but no longer reads it, and
/// locks the state to record the result. Kills arriving in that window must not be able to
/// hold the state lock while they wait for room in the queue.
#[tokio::test]
async fn kills_after_the_owner_stops_reading_cannot_keep_it_from_recording_the_result() -> Result<(), Box<dyn Error>> {
    let registry = Arc::new(ExecRegistry::new());
    let (kill, unread) = mpsc::channel(KILL_QUEUE_DEPTH);
    register(
        &registry,
        Execution {
            state: Mutex::new(ExecutionState::Running),
            kill,
            stdin: None,
        },
    )
    .await;
    let kills: Vec<_> = (0..=KILL_QUEUE_DEPTH)
        .map(|_| {
            let registry = Arc::clone(&registry);
            tokio::spawn(async move { registry.kill(&id(), UnixSignal::Kill).await })
        })
        .collect();
    // Let the kills run until the queue is full and the last one is waiting for room.
    while unread.len() < KILL_QUEUE_DEPTH {
        tokio::task::yield_now().await;
    }
    for _ in 0..KILL_QUEUE_DEPTH {
        tokio::task::yield_now().await;
    }
    let execution = registry.find(&id()).await.ok_or("execution is registered")?;
    assert!(
        tokio::time::timeout(Duration::from_secs(2), execution.state.lock())
            .await
            .is_ok(),
        "a queued kill holds the state lock, so the result is never recorded"
    );
    // The owner returns after recording the result, dropping the receiver.
    drop(unread);
    for kill in kills {
        tokio::time::timeout(Duration::from_secs(2), kill).await??;
    }
    Ok(())
}
