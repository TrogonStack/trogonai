use super::*;

fn content(markdown: &str) -> Content {
    Content {
        markdown: markdown.into(),
        ..Default::default()
    }
}
fn command(action: ThreadAction) -> ThreadCommand {
    ThreadCommand {
        actor_profile: None,
        actor_is_workload: false,
        can_write_locked: false,
        thread_id: "thr-1".into(),
        actor: "ada".into(),
        idempotency_key: None,
        action,
    }
}
fn post() -> ThreadCommand {
    command(ThreadAction::Post {
        channel: "dev/tools".into(),
        content: content("@ada root"),
        labels: Labels::from([("team".into(), "core".into())]),
    })
}
#[test]
fn thread_history_without_actor_kind_still_decodes_and_replays() {
    let initial = ThreadState::default();
    let event = initial.decide(&post()).unwrap().remove(0);
    let mut historical = serde_json::to_value(&event).unwrap();
    historical.as_object_mut().unwrap().remove("actor_is_workload");
    let bytes = serde_json::to_vec(&historical).unwrap();
    let decoded = ThreadEvent::decode(EventData::new("message.posted", &bytes))
        .unwrap()
        .into_decoded()
        .unwrap();
    assert_eq!(decoded.actor_is_workload, None);
    let replayed = initial.evolve(&decoded).unwrap();
    assert_eq!(replayed.root().unwrap().author, "ada");
}

fn execute(state: &mut ThreadState, cmd: &ThreadCommand) -> Result<Vec<ThreadEvent>, ThreadError> {
    let events = state.decide(cmd)?;
    for event in &events {
        *state = std::mem::take(state).evolve(event)?;
    }
    Ok(events)
}
fn reply(id: &str, after: &str) -> ThreadCommand {
    command(ThreadAction::Reply {
        no_sync: None,
        reply_to: None,
        id: id.into(),
        after: Some(after.into()),
        content: content("a reply"),
        labels: Labels::new(),
    })
}

#[test]
fn mentions_are_distinct_and_email_addresses_are_excluded() {
    assert_eq!(
        mentioned_handles("Ping @ada, @build-bot and @ada. Email x@example.com."),
        BTreeSet::from(["ada".into(), "build-bot".into()])
    );
}

#[test]
fn reply_guards_use_the_latest_message_and_replies_inherit_root_labels() {
    let mut state = ThreadState::default();
    execute(&mut state, &post()).unwrap();
    let posted = execute(&mut state, &reply("msg-2", "thr-1")).unwrap();
    assert_eq!(posted[0].effective_labels()["team"], "core");
    assert_eq!(state.decide(&reply("msg-3", "thr-1")), Err(ThreadError::ReplyConflict));
    execute(&mut state, &reply("msg-3", "msg-2")).unwrap();
    assert_eq!(state.message_order, ["thr-1", "msg-2", "msg-3"]);
}

#[test]
fn edit_and_atomic_label_guards_reject_stale_writers() {
    let mut state = ThreadState::default();
    execute(&mut state, &post()).unwrap();
    let edit = command(ThreadAction::Edit {
        id: "thr-1".into(),
        if_revision: Some(1),
        content: content("ping @bill"),
    });
    execute(&mut state, &edit).unwrap();
    assert_eq!(state.decide(&edit), Err(ThreadError::RevisionConflict));
    assert_eq!(state.root().unwrap().mentions, BTreeSet::from(["bill".into()]));
    let changes = vec![
        LabelChange {
            key: "owner".into(),
            condition: LabelCondition::Absent,
            value: Some("bill".into()),
        },
        LabelChange {
            key: "team".into(),
            condition: LabelCondition::Equal("platform".into()),
            value: None,
        },
    ];
    assert_eq!(
        state.decide(&command(ThreadAction::Labels {
            id: "thr-1".into(),
            changes
        })),
        Err(ThreadError::LabelConflict("team".into()))
    );
    assert!(!state.root().unwrap().labels.contains_key("owner"));
    let system_label = LabelChange {
        key: "board.task".into(),
        condition: LabelCondition::Any,
        value: Some("claimed".into()),
    };
    assert_eq!(
        state.decide(&command(ThreadAction::Labels {
            id: "thr-1".into(),
            changes: vec![system_label]
        })),
        Err(ThreadError::Invalid("label key"))
    );
}

#[test]
fn dependency_reaction_reports_deleted_when_the_task_root_was_tombstoned() {
    let mut state = ThreadState::default();
    execute(
        &mut state,
        &command(ThreadAction::CreateTask {
            assignee: None,
            channel: "dev".into(),
            content: content("Follow-up task"),
            labels: Labels::new(),
            needs: BTreeSet::from(["required-task".into()]),
        }),
    )
    .unwrap();
    execute(
        &mut state,
        &command(ThreadAction::Delete {
            id: "thr-1".into(),
            if_revision: None,
        }),
    )
    .unwrap();
    let reactor = command(ThreadAction::Task {
        command: TaskCommand::DependencyChanged {
            dependency: "required-task".into(),
            completed: true,
        },
        now_ms: 0,
    });
    assert_eq!(state.decide(&reactor), Err(ThreadError::Deleted));
}

#[test]
fn retry_receipt_survives_replay_and_delete_without_retaining_the_content() {
    let mut state = ThreadState::default();
    let mut create = post();
    create.idempotency_key = Some("request-1".into());
    let original = execute(&mut state, &create).unwrap().remove(0);
    let old_reply = execute(&mut state, &reply("msg-2", "thr-1")).unwrap().remove(0);
    execute(
        &mut state,
        &command(ThreadAction::Delete {
            id: "thr-1".into(),
            if_revision: Some(1),
        }),
    )
    .unwrap();
    let visible = state.visible_event(&original).unwrap();
    assert!(visible.message.is_deleted());
    assert!(visible.message.mentions.is_empty() && visible.effective_labels().is_empty() && visible.receipt.is_none());
    assert!(state.visible_event(&old_reply).unwrap().effective_labels().is_empty());
    let snapshot = serde_json::to_string(&state).unwrap();
    assert!(!snapshot.contains("@ada root"));
    let restored: ThreadState = serde_json::from_str(&snapshot).unwrap();
    assert_eq!(
        restored.decide(&create),
        Err(ThreadError::AlreadyApplied {
            message_id: "thr-1".into(),
            revision: 1
        })
    );
    create.action = ThreadAction::Delete {
        id: "msg-2".into(),
        if_revision: None,
    };
    assert_eq!(restored.decide(&create), Err(ThreadError::KeyConflict));
}

#[test]
fn task_transitions_update_root_revision_labels_and_keep_actor_scoped_receipts() {
    let mut state = ThreadState::default();
    let create = command(ThreadAction::CreateTask {
        assignee: None,
        channel: "dev".into(),
        content: content("build"),
        labels: Labels::new(),
        needs: BTreeSet::new(),
    });
    execute(&mut state, &create).unwrap();
    assert_eq!(state.root().unwrap().labels["board.task"], "ready");
    let stale = command(ThreadAction::ClaimReady {
        if_revision: 0,
        lease_ms: 100,
        now_ms: 25,
    });
    assert_eq!(state.decide(&stale), Err(ThreadError::RevisionConflict));
    let mut cmd = command(ThreadAction::Task {
        command: TaskCommand::Claim { lease_ms: 100 },
        now_ms: 25,
    });
    cmd.idempotency_key = Some("claim".into());
    let events = execute(&mut state, &cmd).unwrap();
    assert_eq!(events.last().unwrap().change.kind(), "task.claimed");
    assert_eq!(state.root().unwrap().labels["board.task"], "claimed");
    cmd.action = ThreadAction::Task {
        command: TaskCommand::Claim { lease_ms: 100 },
        now_ms: 50,
    };
    assert_eq!(
        state.decide(&cmd),
        Err(ThreadError::AlreadyApplied {
            message_id: "thr-1".into(),
            revision: 2
        })
    );
}

#[test]
fn needs_retry_ignores_server_derived_completion_set() {
    let mut state = ThreadState::default();
    execute(
        &mut state,
        &command(ThreadAction::CreateTask {
            assignee: None,
            channel: "dev".into(),
            content: content("work"),
            labels: Labels::new(),
            needs: BTreeSet::new(),
        }),
    )
    .unwrap();
    let needs = BTreeSet::from(["thr-prerequisite".to_owned()]);
    let mut update = command(ThreadAction::Task {
        command: TaskCommand::SetNeeds {
            needs: needs.clone(),
            completed: BTreeSet::new(),
        },
        now_ms: 10,
    });
    update.idempotency_key = Some("needs".into());
    let persisted = execute(&mut state, &update).unwrap();
    update.action = ThreadAction::Task {
        command: TaskCommand::SetNeeds {
            needs: needs.clone(),
            completed: needs,
        },
        now_ms: 20,
    };
    assert_eq!(
        state.decide(&update),
        Err(ThreadError::AlreadyApplied {
            message_id: "thr-1".into(),
            revision: persisted.last().unwrap().message.revision
        })
    );
}

#[test]
fn codec_distinguishes_foreign_events_from_corrupt_thread_events() {
    let event = ThreadState::default().decide(&post()).unwrap().remove(0);
    let bytes = event.encode().unwrap();
    let kind = event.event_type().unwrap();
    assert_eq!(
        ThreadEvent::decode(EventData::new(kind, &bytes)).unwrap(),
        EventDecodeOutcome::Decoded(event)
    );
    assert_eq!(
        ThreadEvent::decode(EventData::new("grant.added", &[])).unwrap(),
        EventDecodeOutcome::Skipped
    );
    assert!(ThreadEvent::decode(EventData::new(kind, &[])).is_err());
    assert!(ThreadEvent::decode(EventData::new("message.deleted", &bytes)).is_err());
}

#[test]
fn connector_receipt_replay_rejects_forged_identity_and_content_mutation() {
    let mut state = ThreadState::default();
    execute(&mut state, &post()).unwrap();
    let mut cmd = command(ThreadAction::RecordConnectorDelivery {
        message: "thr-1".into(),
        delivery: ConnectorDelivery::new(
            "connector".to_owned().try_into().unwrap(),
            "delivery:destination".to_owned().try_into().unwrap(),
            ConnectorDeliveryAction::Thread {
                target_kind: ConnectorTargetKind::Channel,
                cause: ConnectorSyncCause::Config,
            },
        )
        .unwrap(),
    });
    cmd.actor = "connector".into();
    cmd.actor_is_workload = true;
    let event = state.decide(&cmd).unwrap().remove(0);
    assert!(state.clone().evolve(&event).is_ok());
    let mut wrong_actor = event.clone();
    wrong_actor.actor = "another-connector".into();
    let mut wrong_kind = event.clone();
    wrong_kind.actor_is_workload = Some(false);
    let mut missing_kind = event.clone();
    missing_kind.actor_is_workload = None;
    let mut mutated_message = event.clone();
    mutated_message.message.revision += 1;
    mutated_message.message.content = Some(content("forged content"));
    for forged in [wrong_actor, wrong_kind, missing_kind, mutated_message] {
        assert!(
            state.clone().evolve(&forged).is_err(),
            "connector bookkeeping must preserve its authenticated owner and original message"
        );
    }
}
