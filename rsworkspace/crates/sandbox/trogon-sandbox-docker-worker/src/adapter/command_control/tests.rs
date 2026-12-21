use super::*;

fn completed(family: Vec<FamilyMember>) -> ExecutionState {
    ExecutionState::Completed {
        lease_id: LeaseId::new("lease"),
        exec_id: Some("exec".into()),
        container_id: "container".into(),
        family,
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
