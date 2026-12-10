use super::*;
use trogon_decider::{EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType};
use trogon_decider_runtime::{SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode};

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
    let mut event = initial.decide(&post()).unwrap().remove(0);
    event.actor_is_workload = None;
    let bytes = EventEncode::encode(&event).unwrap();
    let kind = event.event_type().unwrap();
    let decoded = ThreadEvent::decode(EventData::new(kind, &bytes))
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

fn connector_metadata(origin: Option<ConnectorOrigin>) -> ConnectorImportMetadata {
    ConnectorImportMetadata {
        key: ConnectorKey {
            value: "generic".into(),
        }
        .into(),
        from: Default::default(),
        origin: origin.map_or_else(Default::default, Into::into),
        author: ConnectorActor::default().into(),
        mentioned: Default::default(),
        links: Vec::new(),
    }
}

fn connector_root(origin: Option<ConnectorOrigin>) -> ThreadCommand {
    let mut command = command(ThreadAction::ImportConnectorRoot {
        channel: "dev/tools".into(),
        content: content("external root"),
        labels: Labels::new(),
        metadata: connector_metadata(origin),
        no_sync: false,
    });
    command.actor = "connector+generic:user:alice".into();
    command.actor_is_workload = true;
    command
}

fn connector_change(source_context: Option<String>) -> ThreadCommand {
    let mut command = command(ThreadAction::ImportConnectorChange {
        channel: "dev/tools".parse().unwrap(),
        action: Box::new(ThreadAction::Edit {
            id: "thr-1".into(),
            if_revision: None,
            content: content("edited externally"),
        }),
        from: Some(ConnectorKey {
            value: "generic".into(),
        }),
        author: ConnectorActor::default(),
        mentioned: BTreeMap::new(),
        source_context,
    });
    command.actor = "connector+generic:system".into();
    command.actor_is_workload = true;
    command
}

fn imported_origin() -> ConnectorOrigin {
    ConnectorOrigin {
        channel: Some("generic:room".into()),
        thread: "generic:room:discussion".into(),
        message: "message/one".into(),
        subthread: None,
        context: Some("provider-version-1".into()),
    }
}

#[test]
fn connector_source_context_persists_and_requires_an_origin() {
    let mut state = ThreadState::default();
    execute(&mut state, &connector_root(Some(imported_origin()))).unwrap();

    let events = state
        .decide(&connector_change(Some("provider-version-2".into())))
        .unwrap();
    assert_eq!(
        events[0]
            .message
            .as_option()
            .and_then(|message| message.sync_import.as_option())
            .and_then(|metadata| metadata.origin.as_option())
            .and_then(|origin| origin.context.as_deref()),
        Some("provider-version-2")
    );
    for event in &events {
        state = std::mem::take(&mut state).evolve(event).unwrap();
    }
    assert_eq!(
        state
            .root()
            .and_then(|message| message.sync_import.as_option())
            .and_then(|metadata| metadata.origin.as_option())
            .and_then(|origin| origin.context.as_deref()),
        Some("provider-version-2")
    );

    let events = state.decide(&connector_change(None)).unwrap();
    for event in &events {
        state = std::mem::take(&mut state).evolve(event).unwrap();
    }
    assert_eq!(
        state
            .root()
            .and_then(|message| message.sync_import.as_option())
            .and_then(|metadata| metadata.origin.as_option())
            .and_then(|origin| origin.context.as_deref()),
        Some("provider-version-2")
    );

    for invalid in [String::new(), "a".repeat(301), "bad\0context".into()] {
        assert_eq!(
            state.decide(&connector_change(Some(invalid))),
            Err(ThreadError::Invalid("connector source context"))
        );
    }

    let mut without_origin = ThreadState::default();
    execute(&mut without_origin, &connector_root(None)).unwrap();
    assert_eq!(
        without_origin.decide(&connector_change(Some("provider-version-2".into()))),
        Err(ThreadError::Invalid("connector source context"))
    );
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
    assert_eq!(
        posted[0].effective_labels().get("team").map(String::as_str),
        Some("core")
    );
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
    assert_eq!(
        state
            .root()
            .and_then(|root| root.mentions.as_option())
            .map(|mentions| mentions.values.clone()),
        Some(vec!["bill".into()])
    );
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
            observed_position: 0,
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
    assert!(
        visible
            .message
            .as_option()
            .and_then(|message| message.mentions.as_option())
            .is_none_or(StringSet::is_empty)
            && visible.effective_labels().is_empty()
            && !visible.receipt.is_set()
    );
    assert!(state.visible_event(&old_reply).unwrap().effective_labels().is_empty());
    let snapshot = <state_v1::ThreadStateSnapshot as SnapshotPayloadEncode>::encode(state.as_ref()).unwrap();
    assert!(!snapshot.windows(9).any(|window| window == b"@ada root"));
    let restored = ThreadState::from(
        <state_v1::ThreadStateSnapshot as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&snapshot)).unwrap(),
    );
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
    assert_eq!(
        state
            .root()
            .and_then(|root| root.labels.as_option())
            .and_then(|labels| labels.get("board.task"))
            .map(String::as_str),
        Some("ready")
    );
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
    assert_eq!(
        state
            .root()
            .and_then(|root| root.labels.as_option())
            .and_then(|labels| labels.get("board.task"))
            .map(String::as_str),
        Some("claimed")
    );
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
    let bytes = EventEncode::encode(&event).unwrap();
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
    let mut state = ThreadState::default();
    let posted = state.decide(&post()).unwrap().remove(0);
    state = state.evolve(&posted).unwrap();
    let deleted = state
        .decide(&command(ThreadAction::Delete {
            id: "thr-1".into(),
            if_revision: None,
        }))
        .unwrap()
        .remove(0);
    let wrong_type = deleted.event_type().unwrap();
    assert!(ThreadEvent::decode(EventData::new(wrong_type, &bytes)).is_err());
}

#[test]
fn connector_receipt_replay_rejects_forged_identity_and_content_mutation() {
    let mut state = ThreadState::default();
    execute(&mut state, &post()).unwrap();
    let mut cmd = command(ThreadAction::RecordConnectorDelivery {
        message: "thr-1".into(),
        delivery: ConnectorDelivery {
            owner: trogonai_proto::board::v1::PrincipalId {
                value: "connector".into(),
            }
            .into(),
            target: ConnectorTarget {
                value: "delivery:destination".into(),
            }
            .into(),
            action: Some(ConnectorDeliveryActionCase::Thread(Box::new(
                v1::ConnectorThreadDelivery {
                    target_kind: ConnectorTargetKind::Channel.into(),
                    cause: ConnectorSyncCause::Config.into(),
                },
            ))),
        },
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
    let forged = mutated_message.message.as_option_mut().unwrap();
    forged.revision += 1;
    forged.content = Some(content("forged content")).into();
    for forged in [wrong_actor, wrong_kind, missing_kind, mutated_message] {
        assert!(
            state.clone().evolve(&forged).is_err(),
            "connector bookkeeping must preserve its authenticated owner and original message"
        );
    }
}

#[test]
fn delivered_copy_reads_a_recorded_slack_copy_from_any_connector_owner() {
    let mut state = ThreadState::default();
    execute(&mut state, &post()).unwrap();
    let target = "slack-support:C0123ABC:1730000000.000001";
    let mut cmd = command(ThreadAction::RecordConnectorDelivery {
        message: "thr-1".into(),
        delivery: ConnectorDelivery {
            owner: trogonai_proto::board::v1::PrincipalId {
                value: "connector".into(),
            }
            .into(),
            target: ConnectorTarget { value: target.into() }.into(),
            action: Some(ConnectorDeliveryActionCase::Message(Box::new(
                v1::ConnectorMessageDelivery {
                    external: ConnectorCopy {
                        thread: ConnectorTarget { value: target.into() }.into(),
                        message: "1730000000.000002".into(),
                    }
                    .into(),
                    files: ConnectorFiles {
                        status: v1::connector_files::Status::Unspecified.into(),
                        ids: Vec::new(),
                    }
                    .into(),
                },
            ))),
        },
    });
    cmd.actor = "connector".into();
    cmd.actor_is_workload = true;
    assert_eq!(state.connector_delivery().delivered_copy("thr-1", target), None);
    execute(&mut state, &cmd).unwrap();
    let copy = state
        .connector_delivery()
        .delivered_copy("thr-1", target)
        .expect("the receipt is decider state");
    assert_eq!(copy.thread().value, target);
    assert_eq!(copy.message(), "1730000000.000002");
    assert_eq!(
        state
            .connector_delivery()
            .delivered_copy("thr-1", "slack-support:C0123ABC:1730000000.000009"),
        None
    );
    assert_eq!(state.connector_delivery().delivered_copy("msg-other", target), None);
}

#[test]
fn closing_a_claim_attempt_preserves_a_receiver_receipt_that_rejects_a_delayed_grant() {
    let mut state = ThreadState::default();
    execute(
        &mut state,
        &command(ThreadAction::CreateTask {
            assignee: None,
            channel: "dev".into(),
            content: content("build"),
            labels: Labels::new(),
            needs: BTreeSet::new(),
        }),
    )
    .unwrap();
    let revision = state.root().unwrap().revision;
    let key = "board.claim-next.test";
    let mut close = command(ThreadAction::CloseClaimAttempt {
        request: key.into(),
        attempt: 1,
        if_revision: revision,
    });
    close.idempotency_key = Some(key.into());
    execute(&mut state, &close).unwrap();
    assert!(matches!(state.decide(&close), Err(ThreadError::AlreadyApplied { .. })));
    let grant = ThreadCommand {
        action: ThreadAction::ClaimReady {
            if_revision: revision,
            lease_ms: 200,
            now_ms: 10,
        },
        ..close
    };
    assert_eq!(state.decide(&grant), Err(ThreadError::KeyConflict));
}

#[test]
fn redundant_observation_on_completed_dependent_preserves_revision_and_completion() {
    let mut state = ThreadState::default();
    execute(
        &mut state,
        &command(ThreadAction::CreateTask {
            channel: "dev".into(),
            content: content("dependent"),
            needs: BTreeSet::from(["need".into()]),
            assignee: None,
            labels: Labels::new(),
        }),
    )
    .unwrap();
    let observe = |pos| TaskCommand::DependencyChanged {
        dependency: "need".into(),
        completed: true,
        observed_position: pos,
    };
    let action = |c| command(ThreadAction::Task { command: c, now_ms: 1 });
    for c in [
        observe(1),
        TaskCommand::Claim { lease_ms: 100 },
        TaskCommand::Complete { epoch: 1 },
    ] {
        execute(&mut state, &action(c)).unwrap();
    }
    let before = state.clone();
    assert!(state.task().unwrap().completion.is_set());
    let result = execute(&mut state, &action(observe(2)));
    assert!(matches!(result, Err(ThreadError::NoChange)) || result.unwrap().is_empty());
    assert_eq!(before, state);
}

fn quarantined_lease() -> ThreadState {
    let mut state = ThreadState::default();
    execute(
        &mut state,
        &command(ThreadAction::CreateTask {
            assignee: None,
            channel: "dev".into(),
            content: content("review"),
            labels: Labels::new(),
            needs: BTreeSet::new(),
        }),
    )
    .unwrap();
    execute(
        &mut state,
        &command(ThreadAction::Task {
            command: TaskCommand::Claim { lease_ms: 100 },
            now_ms: 25,
        }),
    )
    .unwrap();
    let event = ThreadEvent {
        change: ThreadChange {
            change: Some(
                trogonai_proto::board::threads::v1::TaskQuarantined {
                    prerequisite: "work".into(),
                    batch: "batch".into(),
                    item_index: 1,
                }
                .into(),
            ),
        }
        .into(),
        ..Default::default()
    };
    let bytes = EventEncode::encode(&event).unwrap();
    let replay = ThreadEvent::decode(EventData::new(event.event_type().unwrap(), &bytes))
        .unwrap()
        .into_decoded()
        .unwrap();
    state.evolve(&replay).unwrap()
}

#[test]
fn historical_quarantine_preserves_completion_and_failure_on_the_current_lease() {
    let initial = quarantined_lease();
    let expected = ThreadError::HistoricalRootConflict {
        prerequisite: "work".into(),
    };
    for finish in [
        TaskCommand::Complete { epoch: 1 },
        TaskCommand::Fail {
            epoch: 1,
            reason: "failed".into(),
        },
    ] {
        let mut state = initial.clone();
        let renewal = command(ThreadAction::Task {
            command: TaskCommand::Renew {
                epoch: 1,
                lease_ms: 100,
            },
            now_ms: 26,
        });
        assert_eq!(state.decide(&renewal).unwrap_err(), expected);
        execute(
            &mut state,
            &command(ThreadAction::Task {
                command: finish,
                now_ms: 27,
            }),
        )
        .unwrap();
        assert_eq!(
            state
                .decide(&command(ThreadAction::Task {
                    command: TaskCommand::Claim { lease_ms: 100 },
                    now_ms: 28
                }))
                .unwrap_err(),
            expected
        );
    }
}

#[test]
fn expired_quarantined_task_cannot_be_claimed_again() {
    let mut state = quarantined_lease();
    execute(
        &mut state,
        &command(ThreadAction::Task {
            command: TaskCommand::Expire { epoch: 1 },
            now_ms: 126,
        }),
    )
    .unwrap();
    let claim = command(ThreadAction::ClaimReady {
        if_revision: state.root().unwrap().revision,
        lease_ms: 10,
        now_ms: 127,
    });
    assert_eq!(
        state.decide(&claim).unwrap_err(),
        ThreadError::HistoricalRootConflict {
            prerequisite: "work".into()
        }
    );
}

#[test]
fn fence_preserves_an_applied_receipt() {
    let mut state = ThreadState::default();
    let mut create = post();
    create.idempotency_key = Some("before-fence".into());
    execute(&mut state, &create).unwrap();
    state.0.transfer_fence = Some("transfer".into());
    assert_eq!(
        state.decide(&create),
        Err(ThreadError::AlreadyApplied {
            message_id: "thr-1".into(),
            revision: 1
        })
    );
    assert_eq!(state.decide(&reply("msg-2", "thr-1")), Err(ThreadError::TransferFenced));
}
