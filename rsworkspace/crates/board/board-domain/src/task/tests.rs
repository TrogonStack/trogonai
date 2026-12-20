use super::*;

fn apply(task: &mut Task, command: TaskCommand, actor: &str, now: u64) -> Vec<TaskEvent> {
    let events = task.decide(&command, actor, now).unwrap();
    for event in &events {
        task.apply(event);
    }
    events
}

#[test]
fn holder_loses_lease_at_its_deadline() {
    let lease = Lease {
        holder: "worker".into(),
        epoch: 1,
        expires_at_ms: 20,
    };
    assert!(lease.held_by("worker", 1, 19));
    assert!(!lease.held_by("worker", 1, 20));
}

#[test]
fn expiry_and_renewal_are_fenced_by_attempt_and_deadline() {
    let mut task = Task::create(BTreeSet::new());
    apply(&mut task, TaskCommand::Claim { lease_ms: 10 }, "ada", 100);
    assert_eq!(
        task.decide(&TaskCommand::Claim { lease_ms: 10 }, "bea", 101),
        Err(TaskError::InvalidState)
    );
    assert_eq!(
        task.decide(&TaskCommand::Complete { epoch: 1 }, "bea", 101),
        Err(TaskError::StaleLease)
    );
    apply(&mut task, TaskCommand::Renew { epoch: 1, lease_ms: 20 }, "ada", 105);
    assert!(apply(&mut task, TaskCommand::Expire { epoch: 1 }, "timer", 110).is_empty());
    assert_eq!(
        task.decide(&TaskCommand::Complete { epoch: 1 }, "ada", 125),
        Err(TaskError::StaleLease)
    );
    assert_eq!(
        apply(&mut task, TaskCommand::Expire { epoch: 1 }, "timer", 125),
        vec![expired_event(), ready_event()]
    );
    assert_eq!(
        task.decide(
            &TaskCommand::Block {
                epoch: Some(1),
                reason: "late".into()
            },
            "ada",
            126
        ),
        Err(TaskError::StaleLease)
    );
    apply(&mut task, TaskCommand::Claim { lease_ms: 10 }, "ada", 130);
    assert_eq!(task.attempts(), 2);
    assert!(apply(&mut task, TaskCommand::Expire { epoch: 1 }, "timer", 140).is_empty());
    assert_eq!(
        task.decide(&TaskCommand::Release { epoch: 1 }, "ada", 131),
        Err(TaskError::StaleLease)
    );
}

#[test]
fn failed_work_only_becomes_ready_after_explicit_reopen() {
    let mut task = Task::create(BTreeSet::new());
    apply(&mut task, TaskCommand::Claim { lease_ms: 10 }, "ada", 0);
    apply(
        &mut task,
        TaskCommand::Fail {
            epoch: 1,
            reason: "compilation failed".into(),
        },
        "ada",
        1,
    );
    assert!(apply(&mut task, TaskCommand::Expire { epoch: 1 }, "timer", 30).is_empty());
    assert_eq!(task.status().as_str(), "failed");
    assert_eq!(
        task.decide(&TaskCommand::Claim { lease_ms: 10 }, "ada", 31),
        Err(TaskError::InvalidState)
    );
    assert_eq!(
        apply(&mut task, TaskCommand::Reopen, "ada", 32),
        vec![reopened_event(), ready_event()]
    );
}

#[test]
fn dependency_replay_preserves_blocks_and_ignores_duplicates() {
    let mut task = Task::create(BTreeSet::from(["work".into()]));
    assert_eq!(task.status(), &created_status());
    apply(
        &mut task,
        TaskCommand::Block {
            epoch: None,
            reason: "holiday".into(),
        },
        "ada",
        1,
    );
    let completed = TaskCommand::DependencyChanged {
        observed_position: 0,
        dependency: "work".into(),
        completed: true,
    };
    assert_eq!(apply(&mut task, completed.clone(), "reactor", 2).len(), 1);
    assert!(apply(&mut task, completed, "reactor", 3).is_empty());
    assert_eq!(task.status().as_str(), "blocked");
    assert_eq!(
        apply(&mut task, TaskCommand::Unblock, "ada", 4),
        vec![unblocked_event(), ready_event()]
    );
    apply(
        &mut task,
        TaskCommand::DependencyChanged {
            observed_position: 0,
            dependency: "work".into(),
            completed: false,
        },
        "reactor",
        5,
    );
    assert_eq!(task.status(), &created_status());
}

#[test]
fn graph_rejects_unknown_and_transitively_circular_dependencies() {
    let graph = BTreeMap::from([
        ("a".into(), BTreeSet::from(["b".into()])),
        ("b".into(), BTreeSet::from(["c".into()])),
        ("c".into(), BTreeSet::new()),
    ]);
    assert!(validate_dependencies("d", &BTreeSet::from(["a".into()]), &graph).is_ok());
    assert_eq!(
        validate_dependencies("c", &BTreeSet::from(["a".into()]), &graph),
        Err(TaskError::InvalidDependencies)
    );
    assert_eq!(
        validate_dependencies("d", &BTreeSet::from(["unknown".into()]), &graph),
        Err(TaskError::InvalidDependencies)
    );
}

#[test]
fn claim_candidates_prefer_assignments_preserve_age_and_limit_scan() {
    let unassigned = Task::create(BTreeSet::new());
    let mut assigned = unassigned.clone();
    apply(
        &mut assigned,
        TaskCommand::Assign {
            assignee: Some("ada".into()),
        },
        "ada",
        0,
    );
    let matching = BTreeMap::from([("team".into(), "a".into())]);
    let missing = BTreeMap::new();
    let items = [
        ("old", &unassigned, &matching),
        ("skip", &assigned, &missing),
        ("mine", &assigned, &matching),
        ("new", &unassigned, &matching),
        ("beyond-limit", &assigned, &matching),
    ]
    .map(|(thread_id, task, labels)| ReadyCandidate {
        thread_id,
        task,
        labels,
    });
    assert_eq!(claim_candidates(items, "ada", &matching, 4), vec!["mine", "old", "new"]);
}

#[test]
fn latest_dependency_observation_survives_reordered_completion_and_reopen() {
    let mut task = Task::create(BTreeSet::from(["need".into()]));
    let observed = |position, completed| TaskCommand::DependencyChanged {
        dependency: "need".into(),
        completed,
        observed_position: position,
    };
    apply(&mut task, observed(3, false), "reactor", 1);
    assert!(apply(&mut task, observed(2, true), "reactor", 2).is_empty());
    assert!(task.completed_needs().is_empty());
    apply(&mut task, observed(4, true), "reactor", 3);
    assert!(apply(&mut task, observed(3, false), "reactor", 4).is_empty());
    assert_eq!(task.completed_needs(), &["need"]);
}

#[test]
fn only_the_live_claim_records_the_session_and_it_outlives_only_a_lost_claim() {
    let mut task = Task::create(BTreeSet::new());
    apply(&mut task, TaskCommand::Claim { lease_ms: 10 }, "ada", 100);
    let record = |epoch: u64, session: &str| TaskCommand::RecordSession {
        epoch,
        session: session.into(),
    };
    assert_eq!(task.decide(&record(1, "s1"), "bea", 101), Err(TaskError::StaleLease));
    assert_eq!(task.decide(&record(2, "s1"), "ada", 101), Err(TaskError::StaleLease));
    assert_eq!(task.decide(&record(1, ""), "ada", 101), Err(TaskError::InvalidSession));
    assert_eq!(
        task.decide(&record(1, "s\n1"), "ada", 101),
        Err(TaskError::InvalidSession)
    );
    assert_eq!(
        task.decide(&record(1, &"s".repeat(256)), "ada", 101),
        Err(TaskError::InvalidSession)
    );

    assert_eq!(apply(&mut task, record(1, "s1"), "ada", 101).len(), 1);
    assert_eq!(task.session(), Some("s1"));
    assert_eq!(
        apply(&mut task, record(1, "s1"), "ada", 102).len(),
        1,
        "recording the same session again succeeds rather than failing as no change"
    );
    assert_eq!(task.session(), Some("s1"));

    apply(&mut task, TaskCommand::Expire { epoch: 1 }, "board", 110);
    assert_eq!(task.decide(&record(1, "s2"), "ada", 111), Err(TaskError::StaleLease));
    apply(&mut task, TaskCommand::Claim { lease_ms: 10 }, "bea", 111);
    assert_eq!(task.session(), Some("s1"));
    apply(&mut task, record(2, "s2"), "bea", 112);
    assert_eq!(task.session(), Some("s2"));

    apply(&mut task, TaskCommand::Release { epoch: 2 }, "bea", 113);
    assert_eq!(task.session(), None, "a released claim's turn is settled");
}

#[test]
fn permission_requests_are_fenced_by_epoch_identity_and_offered_options() {
    let mut task = Task::create(BTreeSet::new());
    apply(&mut task, TaskCommand::Claim { lease_ms: 100 }, "worker", 100);
    apply(
        &mut task,
        TaskCommand::RecordSession {
            epoch: 1,
            session: "session-1".into(),
        },
        "worker",
        100,
    );
    let options = vec![
        v1::TaskPermissionOption {
            option_id: "allow-once".into(),
            label: "Allow once".into(),
            kind: "allow_once".into(),
            ..Default::default()
        },
        v1::TaskPermissionOption {
            option_id: "reject-once".into(),
            label: "Reject once".into(),
            kind: "reject_once".into(),
            ..Default::default()
        },
    ];
    apply(
        &mut task,
        TaskCommand::RequestPermission {
            request_id: "first".into(),
            expires_at_ms: 150,
            operation: None,
            epoch: 1,
            session: "session-1".into(),
            tool_call: "call-1".into(),
            options: options.clone(),
        },
        "worker",
        101,
    );
    let request = |options| TaskCommand::RequestPermission {
        request_id: "first".into(),
        expires_at_ms: 150,
        operation: None,
        epoch: 1,
        session: "session-1".into(),
        tool_call: "call-1".into(),
        options,
    };
    assert_eq!(task.decide(&request(options.clone()), "worker", 102), Ok(vec![]));
    let mut altered = request(options.clone());
    if let TaskCommand::RequestPermission { operation, .. } = &mut altered {
        *operation = Some("Delete a different file".into());
    }
    assert_eq!(task.decide(&altered, "worker", 102), Err(TaskError::PermissionPending));
    let mut changed = options;
    changed[0].kind = "allow_always".into();
    assert_eq!(
        task.decide(&request(changed), "worker", 102),
        Err(TaskError::PermissionPending)
    );
    let answer = |cancelled| TaskCommand::AnswerPermission {
        request_id: "first".into(),
        epoch: 1,
        session: "session-1".into(),
        tool_call: "call-1".into(),
        option_id: "allow-once".into(),
        cancelled,
    };
    assert_eq!(answer(false).lease_epoch(), None, "reviewers do not hold the lease");
    assert_eq!(
        task.decide(&answer(true), "reviewer", 102),
        Err(TaskError::PermissionOption)
    );
    let mut replaced = task.clone();
    for session in ["session-1", "session-2"] {
        apply(
            &mut replaced,
            TaskCommand::RecordSession {
                epoch: 1,
                session: session.into(),
            },
            "worker",
            102,
        );
        assert_eq!(replaced.permission().is_some(), session == "session-1");
    }
    assert_eq!(
        replaced.decide(&answer(false), "reviewer", 103),
        Err(TaskError::PermissionMismatch)
    );
    assert_eq!(
        task.permission().map(|permission| permission.tool_call.as_str()),
        Some("call-1")
    );
    assert_eq!(
        task.decide(
            &TaskCommand::AnswerPermission {
                request_id: "first".into(),
                epoch: 1,
                session: "session-1".into(),
                tool_call: "other-call".into(),
                option_id: "allow-once".into(),
                cancelled: false,
            },
            "reviewer",
            102,
        ),
        Err(TaskError::PermissionMismatch)
    );
    assert_eq!(
        task.decide(
            &TaskCommand::AnswerPermission {
                request_id: "first".into(),
                epoch: 1,
                session: "session-1".into(),
                tool_call: "call-1".into(),
                option_id: "unknown".into(),
                cancelled: false,
            },
            "reviewer",
            102,
        ),
        Err(TaskError::PermissionOption)
    );
    apply(
        &mut task,
        TaskCommand::AnswerPermission {
            request_id: "first".into(),
            epoch: 1,
            session: "session-1".into(),
            tool_call: "call-1".into(),
            option_id: "allow-once".into(),
            cancelled: false,
        },
        "reviewer",
        102,
    );
    assert_eq!(
        task.permission()
            .and_then(|permission| permission.response_option_id.as_deref()),
        Some("allow-once")
    );
    assert_eq!(
        task.decide(
            &TaskCommand::AnswerPermission {
                request_id: "first".into(),
                epoch: 1,
                session: "session-1".into(),
                tool_call: "call-1".into(),
                option_id: "reject-once".into(),
                cancelled: false,
            },
            "reviewer",
            103,
        ),
        Err(TaskError::PermissionPending)
    );
    apply(
        &mut task,
        TaskCommand::ClearPermission {
            request_id: "first".into(),
            epoch: 1,
            session: "session-1".into(),
            tool_call: "call-1".into(),
        },
        "worker",
        104,
    );
    assert!(task.permission().is_none());
}

#[test]
fn permission_answer_after_lease_expiry_is_stale() {
    let mut task = Task::create(BTreeSet::new());
    apply(&mut task, TaskCommand::Claim { lease_ms: 10 }, "worker", 100);
    apply(
        &mut task,
        TaskCommand::RecordSession {
            epoch: 1,
            session: "session-1".into(),
        },
        "worker",
        100,
    );
    apply(
        &mut task,
        TaskCommand::RequestPermission {
            request_id: "first".into(),
            expires_at_ms: 150,
            operation: None,
            epoch: 1,
            session: "session-1".into(),
            tool_call: "call-1".into(),
            options: vec![v1::TaskPermissionOption {
                option_id: "allow".into(),
                label: "Allow".into(),
                kind: "allow_once".into(),
                ..Default::default()
            }],
        },
        "worker",
        101,
    );
    assert_eq!(
        task.decide(
            &TaskCommand::AnswerPermission {
                request_id: "first".into(),
                epoch: 1,
                session: "session-1".into(),
                tool_call: "call-1".into(),
                option_id: "allow".into(),
                cancelled: false,
            },
            "reviewer",
            110,
        ),
        Err(TaskError::StaleLease)
    );
}

#[test]
fn lease_epoch_names_exactly_the_commands_decide_fences_on_the_live_claim() {
    let mut task = Task::create(BTreeSet::new());
    apply(&mut task, TaskCommand::Claim { lease_ms: 10 }, "ada", 100);
    let commands = [
        TaskCommand::Claim { lease_ms: 10 },
        TaskCommand::Renew { epoch: 1, lease_ms: 20 },
        TaskCommand::Release { epoch: 1 },
        TaskCommand::Complete { epoch: 1 },
        TaskCommand::CompleteWithReply {
            epoch: 1,
            id: "reply".into(),
            markdown: "done".into(),
        },
        TaskCommand::FinishReview {
            epoch: 1,
            accepted: true,
        },
        TaskCommand::Fail {
            epoch: 1,
            reason: "broken".into(),
        },
        TaskCommand::RecordSession {
            epoch: 1,
            session: "s1".into(),
        },
        TaskCommand::Block {
            epoch: Some(1),
            reason: "waiting".into(),
        },
        TaskCommand::Block {
            epoch: None,
            reason: "waiting".into(),
        },
        TaskCommand::Unblock,
        TaskCommand::Cancel,
        TaskCommand::Reopen,
        TaskCommand::Assign {
            assignee: Some("bea".into()),
        },
        TaskCommand::SetNeeds {
            needs: BTreeSet::from(["need".to_owned()]),
            completed: BTreeSet::new(),
        },
        TaskCommand::DependencyChanged {
            dependency: "need".into(),
            completed: true,
            observed_position: 1,
        },
        TaskCommand::Expire { epoch: 1 },
    ];
    for command in commands {
        let fenced = task.decide(&command, "ada", 101).is_ok()
            && task.decide(&command, "bea", 101) == Err(TaskError::StaleLease);
        assert_eq!(
            command.lease_epoch().is_some(),
            fenced,
            "{command:?}: lease_epoch must agree with whether decide requires the live claim"
        );
        if fenced {
            assert_eq!(command.lease_epoch(), Some(1), "{command:?}");
        }
    }
}

#[test]
fn permission_instance_expires_even_if_the_lease_is_renewed() {
    let mut task = Task::create(BTreeSet::new());
    apply(&mut task, TaskCommand::Claim { lease_ms: 1000 }, "worker", 100);
    apply(
        &mut task,
        TaskCommand::RecordSession {
            epoch: 1,
            session: "session".into(),
        },
        "worker",
        100,
    );
    let request = |id: &str, expires_at_ms| TaskCommand::RequestPermission {
        request_id: id.into(),
        expires_at_ms,
        epoch: 1,
        session: "session".into(),
        tool_call: "call".into(),
        operation: None,
        options: vec![v1::TaskPermissionOption {
            option_id: "yes".into(),
            label: "Allow".into(),
            kind: "allow_once".into(),
        }],
    };
    let answer = |id: &str| TaskCommand::AnswerPermission {
        request_id: id.into(),
        epoch: 1,
        session: "session".into(),
        tool_call: "call".into(),
        option_id: "yes".into(),
        cancelled: false,
    };
    let clear = |id: &str| TaskCommand::ClearPermission {
        request_id: id.into(),
        epoch: 1,
        session: "session".into(),
        tool_call: "call".into(),
    };
    apply(&mut task, request("a", 150), "worker", 101);
    apply(
        &mut task,
        TaskCommand::Renew {
            epoch: 1,
            lease_ms: 2000,
        },
        "worker",
        110,
    );
    assert!(task.decide(&answer("a"), "reviewer", 149).is_ok());
    assert_eq!(
        task.decide(&answer("a"), "reviewer", 150),
        Err(TaskError::PermissionMismatch)
    );
    apply(&mut task, request("b", 180), "worker", 150);
    assert_eq!(
        task.decide(&answer("a"), "reviewer", 151),
        Err(TaskError::PermissionMismatch)
    );
    assert_eq!(
        task.decide(&clear("a"), "worker", 151),
        Err(TaskError::PermissionMismatch)
    );
    apply(&mut task, clear("b"), "worker", 152);
    assert_eq!(
        task.decide(&request("a", 200), "worker", 153),
        Err(TaskError::PermissionMismatch)
    );
    apply(&mut task, request("c", 200), "worker", 153);
    assert_eq!(
        task.decide(&answer("b"), "reviewer", 154),
        Err(TaskError::PermissionMismatch)
    );
    apply(&mut task, answer("c"), "reviewer", 154);
}
