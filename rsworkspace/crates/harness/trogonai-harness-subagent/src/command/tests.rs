use super::*;

fn creating() -> CreateInput {
    CreateInput {
        name: Some("reviewer".to_owned()),
        mode: Some(Mode::Persistent),
        ..CreateInput::default()
    }
}

fn inspecting() -> InspectInput {
    InspectInput {
        id: Some("child-1".to_owned()),
        sections: vec![InspectSection::Status],
        ..InspectInput::default()
    }
}

#[test]
fn a_command_names_exactly_one_thing_to_do() {
    assert_eq!(
        Command::validated(CommandInput::default()),
        Err(ValidationError::InvalidBranchSelection)
    );
    assert_eq!(
        Command::validated(CommandInput {
            create: Some(creating()),
            inspect: Some(inspecting()),
            ..CommandInput::default()
        }),
        Err(ValidationError::InvalidBranchSelection)
    );
    assert!(matches!(
        Command::validated(CommandInput {
            lifecycle: Some(LifecycleInput {
                id: "child-1".to_owned(),
                action: LifecycleAction::Cancel,
            }),
            ..CommandInput::default()
        }),
        Ok(Command::Lifecycle(_))
    ));
}

#[test]
fn creating_a_child_needs_a_name_and_a_mode() {
    assert_eq!(
        CreateCommand::validated(CreateInput::default()),
        Err(ValidationError::MissingName)
    );
    assert_eq!(
        CreateCommand::validated(CreateInput {
            name: Some("reviewer".to_owned()),
            ..CreateInput::default()
        }),
        Err(ValidationError::MissingMode)
    );
}

#[test]
fn a_one_off_child_with_nothing_to_do_is_refused() {
    assert_eq!(
        CreateCommand::validated(CreateInput {
            mode: Some(Mode::OneOff),
            ..creating()
        }),
        Err(ValidationError::MissingOneOffPrompt)
    );
    assert!(
        CreateCommand::validated(CreateInput {
            mode: Some(Mode::OneOff),
            prompt: Some("review this".to_owned()),
            ..creating()
        })
        .is_ok()
    );
}

#[test]
fn a_child_nobody_gave_a_permission_mode_gets_one_that_is_not_asked_for() {
    let command = CreateCommand::validated(creating()).expect("a name and a mode is enough");
    assert_eq!(command.configuration.permission_mode, PermissionMode::Yolo);
    assert!(!command.permission_mode_explicit);

    let command = CreateCommand::validated(CreateInput {
        permission_mode: Some(PermissionMode::Yolo),
        ..creating()
    })
    .expect("saying the default out loud is still valid");
    assert!(command.permission_mode_explicit);
}

#[test]
fn creating_checks_the_name_the_model_and_the_prompt() {
    assert_eq!(
        CreateCommand::validated(CreateInput {
            name: Some(String::new()),
            ..creating()
        }),
        Err(ValidationError::InvalidName)
    );
    assert_eq!(
        CreateCommand::validated(CreateInput {
            model: Some(String::new()),
            ..creating()
        }),
        Err(ValidationError::InvalidModel)
    );
    assert_eq!(
        CreateCommand::validated(CreateInput {
            prompt: Some("a\0b".to_owned()),
            ..creating()
        }),
        Err(ValidationError::InvalidPrompt)
    );
}

#[test]
fn inspecting_needs_a_child_and_something_to_look_at() {
    assert_eq!(
        InspectCommand::validated(InspectInput::default()),
        Err(ValidationError::MissingInspectId)
    );
    assert_eq!(
        InspectCommand::validated(InspectInput {
            id: Some("..".to_owned()),
            ..inspecting()
        }),
        Err(ValidationError::InvalidId)
    );
    assert_eq!(
        InspectCommand::validated(InspectInput {
            sections: Vec::new(),
            ..inspecting()
        }),
        Err(ValidationError::InvalidInspectSections)
    );
    assert_eq!(
        InspectCommand::validated(InspectInput {
            sections: vec![InspectSection::Status, InspectSection::Status],
            ..inspecting()
        }),
        Err(ValidationError::InvalidInspectSections)
    );
}

#[test]
fn inspecting_checks_the_page_size_and_the_cursor() {
    assert_eq!(
        InspectCommand::validated(InspectInput {
            limit: Some(0),
            ..inspecting()
        }),
        Err(ValidationError::InvalidPageLimit)
    );
    assert_eq!(
        InspectCommand::validated(InspectInput {
            cursor: Some("nonsense".to_owned()),
            ..inspecting()
        }),
        Err(ValidationError::InvalidCursor)
    );
    let command = InspectCommand::validated(InspectInput {
        cursor: Some("v1:3:9".to_owned()),
        ..inspecting()
    })
    .expect("a cursor this crate wrote is a cursor");
    assert_eq!(
        command.cursor,
        Some(Cursor {
            generation: 3,
            offset: 9,
        })
    );
    assert_eq!(command.limit, PageLimit::DEFAULT);
}

#[test]
fn waiting_needs_somewhere_to_watch_and_something_to_watch_for() {
    let waiting = InspectWaitInput {
        until: Some(InspectWaitUntil::Settled),
        after_generation: None,
        timeout_ms: Some(1000),
    };
    assert_eq!(
        InspectCommand::validated(InspectInput {
            wait: Some(waiting),
            cursor: Some("v1:1:0".to_owned()),
            ..inspecting()
        }),
        Err(ValidationError::InvalidInspectWait)
    );
    assert_eq!(
        InspectCommand::validated(InspectInput {
            wait: Some(waiting),
            sections: vec![InspectSection::Events],
            ..inspecting()
        }),
        Err(ValidationError::InvalidInspectWait)
    );
    assert_eq!(
        InspectCommand::validated(InspectInput {
            wait: Some(InspectWaitInput { until: None, ..waiting }),
            ..inspecting()
        }),
        Err(ValidationError::InvalidInspectWait)
    );
    assert_eq!(
        InspectCommand::validated(InspectInput {
            wait: Some(InspectWaitInput {
                timeout_ms: Some(MAX_INSPECT_WAIT_MS + 1),
                ..waiting
            }),
            ..inspecting()
        }),
        Err(ValidationError::InvalidInspectWait)
    );
    assert!(
        InspectCommand::validated(InspectInput {
            wait: Some(waiting),
            ..inspecting()
        })
        .is_ok()
    );
}

#[test]
fn waiting_is_over_when_the_child_stops_on_its_own() {
    let wait = InspectWait {
        until: InspectWaitUntil::Settled,
        after_generation: None,
        timeout_ms: 1000,
    };
    assert!(wait.satisfied_by(1, State::Idle));
    assert!(!wait.satisfied_by(1, State::Running));

    let wait = InspectWait {
        after_generation: Some(4),
        ..wait
    };
    assert!(!wait.satisfied_by(4, State::Idle));
    assert!(wait.satisfied_by(5, State::Idle));
}

#[test]
fn a_message_is_something_to_say_or_somewhere_a_child_got_to() {
    assert_eq!(
        MessageCommand::validated(MessageInput::default()),
        Err(ValidationError::InvalidNestedBranchSelection)
    );
    assert_eq!(
        MessageCommand::validated(MessageInput {
            send: Some(MessageSendInput {
                id: "child-1".to_owned(),
                content: "hello".to_owned(),
            }),
            milestone: Some(MessageMilestoneInput {
                name: "half".to_owned(),
            }),
        }),
        Err(ValidationError::InvalidNestedBranchSelection)
    );
    assert_eq!(
        MessageCommand::validated(MessageInput {
            send: Some(MessageSendInput {
                id: "child-1".to_owned(),
                content: String::new(),
            }),
            milestone: None,
        }),
        Err(ValidationError::InvalidMessage)
    );
    assert!(matches!(
        MessageCommand::validated(MessageInput {
            send: None,
            milestone: Some(MessageMilestoneInput {
                name: "half".to_owned(),
            }),
        }),
        Ok(MessageCommand::Milestone { .. })
    ));
}

#[test]
fn a_relationship_change_says_which_parent_when_it_needs_one() {
    let moving = RelationshipInput {
        action: RelationshipAction::Reparent,
        id: "child-1".to_owned(),
        parent_id: None,
    };
    assert_eq!(
        RelationshipCommand::validated(moving.clone()),
        Err(ValidationError::InvalidRelationship)
    );
    assert_eq!(
        RelationshipCommand::validated(RelationshipInput {
            action: RelationshipAction::Detach,
            parent_id: Some("parent-1".to_owned()),
            ..moving.clone()
        }),
        Err(ValidationError::InvalidRelationship)
    );
    assert_eq!(
        RelationshipCommand::validated(RelationshipInput {
            parent_id: Some("child-1".to_owned()),
            ..moving.clone()
        }),
        Err(ValidationError::InvalidRelationship)
    );
    assert!(
        RelationshipCommand::validated(RelationshipInput {
            parent_id: Some("parent-1".to_owned()),
            ..moving
        })
        .is_ok()
    );
}

#[test]
fn reconfiguring_a_child_has_to_change_something_about_it() {
    assert_eq!(
        ConfigureCommand::validated(ConfigureInput {
            id: "child-1".to_owned(),
            name: None,
            model: None,
            effort: None,
            permission_mode: None,
            notifications: None,
        }),
        Err(ValidationError::EmptyConfiguration)
    );
    let command = ConfigureCommand::validated(ConfigureInput {
        id: "child-1".to_owned(),
        name: Some("auditor".to_owned()),
        model: None,
        effort: None,
        permission_mode: None,
        notifications: None,
    })
    .expect("a new name is a change");
    assert_eq!(command.name.expect("the name was changed").as_str(), "auditor");
}
