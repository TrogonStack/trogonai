use crate::connection_permissions_writer::{
    ClearConnectionPermissionCommand, ConnectionPermissionCommandError, InitializeConnectionPermissionCommand,
    SetConnectionPermissionCommand,
};
use buffa::MessageField;
use trogon_decider::{EventData, EventDecode as _, EventEncode as _, EventType as _, Evolve as _};
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectionId;
use trogonai_identity_proto::trogonai::platform::workload_identity::v1alpha1::WorkloadRole;
use trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::{PolicySubject, policy_subject};
use trogonai_policy_proto::connection_permissions::v1alpha1 as v1;

use super::{
    ConnectionPermissionEvent, ConnectionPermissionEvolveError, ConnectionPermissionInputError,
    ConnectionPermissionState, ConnectionPermissionStreamId,
};

fn node(value: &str) -> NodeId {
    NodeId {
        value: value.to_owned(),
    }
}

fn subject(value: &str) -> PolicySubject {
    PolicySubject {
        subject: Some(policy_subject::Subject::Node(Box::new(node(value)))),
    }
}

fn parent(value: &str) -> v1::ConnectionPermissionParent {
    v1::ConnectionPermissionParent {
        subject: MessageField::some(subject(value)),
    }
}

fn policy() -> v1::ConnectionPermissionPolicy {
    v1::ConnectionPermissionPolicy {
        permitted: vec![v1::ConnectionPermit {
            target: MessageField::some(v1::ConnectionTarget {
                target: Some(v1::connection_target::Target::ConnectionId(Box::new(ConnectionId {
                    value: "connection-1".to_owned(),
                }))),
            }),
            ..Default::default()
        }],
    }
}

fn initialized(value: &str) -> ConnectionPermissionEvent {
    ConnectionPermissionEvent(v1::ConnectionPermissionEvent {
        event: Some(v1::connection_permission_event::Event::ConnectionPermissionInitialized(
            Box::new(v1::ConnectionPermissionInitialized {
                subject: MessageField::some(subject(value)),
                policy: MessageField::some(policy()),
                provisioning_id: Some("provisioning-1".to_owned()),
                resource_parent: MessageField::some(parent(value)),
            }),
        )),
    })
}

fn set(value: &str) -> ConnectionPermissionEvent {
    ConnectionPermissionEvent(v1::ConnectionPermissionEvent {
        event: Some(v1::connection_permission_event::Event::ConnectionPermissionSet(
            Box::new(v1::ConnectionPermissionSet {
                subject: MessageField::some(subject(value)),
                policy: MessageField::some(policy()),
                resource_parent: MessageField::some(parent(value)),
            }),
        )),
    })
}

fn cleared(value: &str) -> ConnectionPermissionEvent {
    ConnectionPermissionEvent(v1::ConnectionPermissionEvent {
        event: Some(v1::connection_permission_event::Event::ConnectionPermissionCleared(
            Box::new(v1::ConnectionPermissionCleared {
                subject: MessageField::some(subject(value)),
                resource_parent: MessageField::some(parent(value)),
            }),
        )),
    })
}

fn replay(events: &[ConnectionPermissionEvent]) -> Result<ConnectionPermissionState, ConnectionPermissionEvolveError> {
    events
        .iter()
        .try_fold(ConnectionPermissionState::default(), |state, event| state.evolve(event))
}

#[test]
fn workload_subject_has_a_stable_stream_identity() {
    let subject = PolicySubject {
        subject: Some(policy_subject::Subject::Workload(
            WorkloadRole::WORKLOAD_ROLE_FILES.into(),
        )),
    };
    let stream = ConnectionPermissionStreamId::from_subject(&subject).expect("workload subject");
    assert_eq!(
        stream.to_string(),
        format!("workload.{}", hex::encode(4i32.to_be_bytes()))
    );
}

#[test]
fn non_files_workload_subjects_are_rejected_by_stream_and_replay() {
    for role in [
        WorkloadRole::WORKLOAD_ROLE_EGRESS_PROXY,
        WorkloadRole::WORKLOAD_ROLE_AGENT,
        WorkloadRole::WORKLOAD_ROLE_SUPERVISOR,
    ] {
        let subject = PolicySubject {
            subject: Some(policy_subject::Subject::Workload(role.into())),
        };
        assert!(ConnectionPermissionStreamId::from_subject(&subject).is_err());

        let mut policy = policy();
        policy.permitted[0].workload_purposes = vec![v1::WorkloadPurpose::WORKLOAD_PURPOSE_FILE_IMPORT.into()];
        let event = ConnectionPermissionEvent(v1::ConnectionPermissionEvent {
            event: Some(v1::connection_permission_event::Event::ConnectionPermissionInitialized(
                Box::new(v1::ConnectionPermissionInitialized {
                    subject: MessageField::some(subject.clone()),
                    policy: MessageField::some(policy),
                    provisioning_id: None,
                    resource_parent: MessageField::some(v1::ConnectionPermissionParent {
                        subject: MessageField::some(subject),
                    }),
                }),
            )),
        });
        assert_eq!(
            replay(&[event]).expect_err("non-Files workload subject"),
            ConnectionPermissionEvolveError::Invalid(ConnectionPermissionInputError::InvalidPermit)
        );
    }
}

#[test]
fn workload_policy_requires_a_purpose_and_agent_policy_forbids_it() {
    let workload_subject_value = PolicySubject {
        subject: Some(policy_subject::Subject::Workload(
            WorkloadRole::WORKLOAD_ROLE_FILES.into(),
        )),
    };
    let without_purpose = ConnectionPermissionEvent(v1::ConnectionPermissionEvent {
        event: Some(v1::connection_permission_event::Event::ConnectionPermissionInitialized(
            Box::new(v1::ConnectionPermissionInitialized {
                subject: MessageField::some(workload_subject_value.clone()),
                policy: MessageField::some(policy()),
                provisioning_id: None,
                resource_parent: MessageField::some(v1::ConnectionPermissionParent {
                    subject: MessageField::some(workload_subject_value),
                }),
            }),
        )),
    });
    assert_eq!(
        replay(&[without_purpose]).expect_err("workload permit without purpose"),
        ConnectionPermissionEvolveError::Invalid(ConnectionPermissionInputError::InvalidPermit)
    );

    let mut with_purpose = policy();
    with_purpose.permitted[0].workload_purposes = vec![v1::WorkloadPurpose::WORKLOAD_PURPOSE_FILE_IMPORT.into()];
    let workload_subject = PolicySubject {
        subject: Some(policy_subject::Subject::Workload(
            WorkloadRole::WORKLOAD_ROLE_FILES.into(),
        )),
    };
    let valid = ConnectionPermissionEvent(v1::ConnectionPermissionEvent {
        event: Some(v1::connection_permission_event::Event::ConnectionPermissionInitialized(
            Box::new(v1::ConnectionPermissionInitialized {
                subject: MessageField::some(workload_subject.clone()),
                policy: MessageField::some(with_purpose),
                provisioning_id: None,
                resource_parent: MessageField::some(v1::ConnectionPermissionParent {
                    subject: MessageField::some(workload_subject),
                }),
            }),
        )),
    });
    let state = replay(&[valid]).expect("workload permit with purpose");
    assert_eq!(
        state
            .initialized()
            .and_then(|initialized| initialized.policy.as_option())
            .and_then(|policy| policy.permitted.first())
            .map(|permit| permit.workload_purposes.clone()),
        Some(vec![v1::WorkloadPurpose::WORKLOAD_PURPOSE_FILE_IMPORT.into()])
    );

    let mut agent_subject = subject("agent-1");
    agent_subject.subject = Some(policy_subject::Subject::AgentId(Box::new(
        trogonai_identity_proto::trogonai::agents::agents::v1alpha1::AgentId {
            value: "agent-1".to_owned(),
        },
    )));
    let mut agent_policy = policy();
    agent_policy.permitted[0].workload_purposes = vec![v1::WorkloadPurpose::WORKLOAD_PURPOSE_FILE_IMPORT.into()];
    let agent_event = ConnectionPermissionEvent(v1::ConnectionPermissionEvent {
        event: Some(v1::connection_permission_event::Event::ConnectionPermissionInitialized(
            Box::new(v1::ConnectionPermissionInitialized {
                subject: MessageField::some(agent_subject.clone()),
                policy: MessageField::some(agent_policy),
                provisioning_id: None,
                resource_parent: MessageField::some(v1::ConnectionPermissionParent {
                    subject: MessageField::some(agent_subject),
                }),
            }),
        )),
    });
    assert_eq!(
        replay(&[agent_event]).expect_err("agent permit with workload purpose"),
        ConnectionPermissionEvolveError::Invalid(ConnectionPermissionInputError::InvalidPermit)
    );
}

#[test]
fn clear_retains_identity_and_removes_policy() {
    let state = replay(&[initialized("node-1"), cleared("node-1")]).expect("valid history");
    let initialized = state.initialized().expect("initialized");
    assert_eq!(initialized.subject.as_option(), Some(&subject("node-1")));
    assert_eq!(initialized.provisioning_id.as_deref(), Some("provisioning-1"));
    assert!(initialized.policy.as_option().is_none());
}

#[test]
fn set_after_clear_restores_policy_without_replacing_origin() {
    let mut state = replay(&[initialized("node-1")]).expect("initialized");
    let origin = std::ptr::from_ref(state.initialized().expect("initialized"));
    for event in [cleared("node-1"), set("node-1")] {
        state = state.evolve(&event).expect("valid history");
        assert_eq!(std::ptr::from_ref(state.initialized().expect("initialized")), origin);
    }
    let initialized = state.initialized().expect("initialized");
    assert_eq!(initialized.provisioning_id.as_deref(), Some("provisioning-1"));
    assert_eq!(
        initialized.policy.as_option().map(|policy| policy.permitted.len()),
        Some(1)
    );
}

#[test]
fn mutations_before_initialization_are_rejected() {
    assert_eq!(
        replay(&[set("node-1")]).expect_err("set before genesis"),
        ConnectionPermissionEvolveError::MissingGenesis
    );
    assert_eq!(
        replay(&[cleared("node-1")]).expect_err("clear before genesis"),
        ConnectionPermissionEvolveError::MissingGenesis
    );
}

#[test]
fn repeated_genesis_and_subject_changes_are_rejected() {
    assert_eq!(
        replay(&[initialized("node-1"), initialized("node-1")]).expect_err("repeated genesis"),
        ConnectionPermissionEvolveError::AlreadyInitialized
    );
    assert_eq!(
        replay(&[initialized("node-1"), set("node-2")]).expect_err("subject change"),
        ConnectionPermissionEvolveError::SubjectMismatch
    );
}

#[test]
fn empty_policy_and_blank_provisioning_are_rejected() {
    let mut event = initialized("node-1");
    let v1::connection_permission_event::Event::ConnectionPermissionInitialized(genesis) =
        event.0.event.as_mut().expect("event")
    else {
        unreachable!()
    };
    genesis.policy = MessageField::some(v1::ConnectionPermissionPolicy::default());
    assert_eq!(
        replay(&[event]).expect_err("empty policy"),
        ConnectionPermissionEvolveError::Invalid(ConnectionPermissionInputError::EmptyPolicy)
    );

    let mut event = initialized("node-1");
    let v1::connection_permission_event::Event::ConnectionPermissionInitialized(genesis) =
        event.0.event.as_mut().expect("event")
    else {
        unreachable!()
    };
    genesis.provisioning_id = Some("  ".to_owned());
    assert_eq!(
        replay(&[event]).expect_err("blank provisioning id"),
        ConnectionPermissionEvolveError::Invalid(ConnectionPermissionInputError::BlankProvisioningId)
    );
}

#[test]
fn codec_round_trips_each_event_and_rejects_unknown_types() {
    for event in [initialized("node-1"), set("node-1"), cleared("node-1")] {
        let event_type = event.event_type().expect("event type");
        let payload = event.encode().expect("payload");
        let decoded = ConnectionPermissionEvent::decode(EventData::new(event_type, &payload)).expect("decode");
        let Some(decoded) = decoded else {
            panic!("owned event was skipped")
        };
        assert_eq!(decoded, event);
    }
    let decoded = ConnectionPermissionEvent::decode(EventData::new("example.Unknown", &[])).expect("unknown decodes");
    assert_eq!(decoded, None);
}

#[test]
fn empty_policy_is_rejected_at_construction() {
    let command = InitializeConnectionPermissionCommand::try_from(v1::InitializeConnectionPermission {
        subject: subject("node").into(),
        policy: v1::ConnectionPermissionPolicy::default().into(),
        resource_parent: parent("node").into(),
        provisioning_id: None,
    });
    assert!(matches!(
        command,
        Err(ConnectionPermissionCommandError::Invalid(
            ConnectionPermissionInputError::EmptyPolicy
        ))
    ));
}

#[test]
fn permission_commands_require_a_consistent_subject_and_policy() {
    let set = SetConnectionPermissionCommand::try_from(v1::SetConnectionPermission {
        subject: subject("node").into(),
        policy: MessageField::none(),
        resource_parent: parent("node").into(),
    });
    assert!(matches!(
        set,
        Err(ConnectionPermissionCommandError::Invalid(
            ConnectionPermissionInputError::MissingField("policy")
        ))
    ));
    let clear = ClearConnectionPermissionCommand::try_from(v1::ClearConnectionPermission {
        subject: subject("node").into(),
        resource_parent: parent("another").into(),
    });
    assert!(matches!(
        clear,
        Err(ConnectionPermissionCommandError::Invalid(
            ConnectionPermissionInputError::ParentMismatch
        ))
    ));
    let initialize = InitializeConnectionPermissionCommand::try_from(v1::InitializeConnectionPermission {
        subject: subject("node").into(),
        policy: policy().into(),
        resource_parent: parent("node").into(),
        provisioning_id: Some("provisioning-1".to_owned()),
    });
    assert!(matches!(
        initialize,
        Err(ConnectionPermissionCommandError::ProvisioningIdRequiresAgent)
    ));
}
