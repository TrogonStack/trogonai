use super::*;

fn completed(family: Vec<FamilyMember>) -> ExecutionState {
    ExecutionState::Completed {
        lease_id: LeaseId::new("lease"),
        exec_id: Some("exec".into()),
        container_id: "container".into(),
        family,
        family_overflow: false,
        output: CommandOutput::default(),
    }
}

#[tokio::test]
async fn a_family_commit_preserves_concurrently_discovered_members() {
    let checked = FamilyMember { pid: 2, start_time: 3 };
    let concurrent = FamilyMember { pid: 4, start_time: 5 };
    let execution_id = ExecutionId::new("execution");
    let executions = Mutex::new(HashMap::from([(
        execution_id.clone(),
        completed(vec![checked, concurrent]),
    )]));

    let current =
        DockerWorkerProvider::commit_family(&executions, &execution_id, std::slice::from_ref(&checked), Vec::new())
            .await;

    assert_eq!(current, vec![concurrent]);
    assert_eq!(
        executions
            .lock()
            .await
            .get(&execution_id)
            .map(|state| state.family().to_vec()),
        Some(vec![concurrent])
    );
}

#[tokio::test]
async fn a_family_commit_adds_the_survivors_the_scan_saw() {
    let checked = FamilyMember { pid: 2, start_time: 3 };
    let survivor = FamilyMember { pid: 4, start_time: 5 };
    let execution_id = ExecutionId::new("execution");
    let executions = Mutex::new(HashMap::from([(execution_id.clone(), completed(vec![checked]))]));

    let current = DockerWorkerProvider::commit_family(
        &executions,
        &execution_id,
        std::slice::from_ref(&checked),
        vec![survivor],
    )
    .await;

    assert_eq!(current, vec![survivor]);
    assert_eq!(
        executions
            .lock()
            .await
            .get(&execution_id)
            .map(|state| state.family().to_vec()),
        Some(vec![survivor])
    );
}

fn running(family: Vec<FamilyMember>) -> ExecutionState {
    ExecutionState::Running {
        lease_id: LeaseId::new("lease"),
        exec_id: Some("exec".into()),
        container_id: "container".into(),
        family,
        stdin: None,
        task: None,
        stdin_task: None,
        uncertainty: None,
        collector_error: None,
        exit: None,
        family_overflow: false,
    }
}

/// A family that overflowed the tracking bound keeps an untracked survivor from being certified
/// absent: the overflow is recorded, and an empty tracked family afterwards must not read as the
/// whole tree ending.
#[tokio::test]
async fn an_overflowed_family_keeps_an_untracked_survivor_from_certifying_absence() {
    let execution_id = ExecutionId::new("overflow");
    let full: Vec<FamilyMember> = (2..(MAX_FAMILY_MEMBERS as u32 + 2))
        .map(|pid| FamilyMember {
            pid,
            start_time: u64::from(pid),
        })
        .collect();
    let dropped = FamilyMember {
        pid: 9999,
        start_time: 99,
    };
    let executions = Mutex::new(HashMap::from([(execution_id.clone(), running(full.clone()))]));

    // The tracked family is full, so the newly discovered survivor cannot be committed: the
    // overflow is recorded instead of being silently dropped.
    let current = DockerWorkerProvider::commit_family(&executions, &execution_id, &[], vec![dropped]).await;
    assert_eq!(current.len(), MAX_FAMILY_MEMBERS);
    assert!(
        executions
            .lock()
            .await
            .get(&execution_id)
            .is_some_and(|state| state.family_overflow())
    );

    // Every tracked member ends: the empty family still certifies nothing, because the overflow
    // flag remembers the survivor that could never be tracked.
    let current = DockerWorkerProvider::commit_family(&executions, &execution_id, &full, Vec::new()).await;
    assert!(current.is_empty());
    assert!(
        executions
            .lock()
            .await
            .get(&execution_id)
            .is_some_and(|state| state.family_overflow())
    );
}

/// A family that overflowed the tracking bound stays unprovable after the exec records its output:
/// the overflow is carried into the completed state, so an empty tracked family still certifies
/// nothing.
#[tokio::test]
async fn an_overflowed_family_stays_unprovable_after_completion() {
    let execution_id = ExecutionId::new("overflow-complete");
    let executions = Mutex::new(HashMap::from([(execution_id.clone(), running(Vec::new()))]));
    if let Some(state) = executions.lock().await.get_mut(&execution_id) {
        state.set_family_overflow();
    }
    let output: anyhow::Result<CommandOutput> = Ok(CommandOutput::default());
    DockerWorkerProvider::record_command_result(&executions, &LeaseId::new("lease"), &execution_id, &output).await;
    let executions = executions.lock().await;
    let state = executions.get(&execution_id);
    assert!(matches!(state, Some(ExecutionState::Completed { .. })));
    assert!(state.is_some_and(ExecutionState::family_overflow));
    assert!(state.is_some_and(|state| state.family().is_empty()));
}
