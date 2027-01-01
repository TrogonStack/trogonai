use buffa::Inline;
use trogon_decider_runtime::{AppendStreamRequest, AppendStreamResponse, InMemoryStore, ReadStreamResponse};
use trogon_decider_testing::TestCase;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::{
    EgressDestination as WireDestination, EgressHost,
};
use trogonai_identity_proto::trogonai::agents::agents::v1alpha1::AgentId;

use super::*;

fn agent(value: &str) -> MessageField<PolicySubject, Inline<PolicySubject>> {
    MessageField::some(PolicySubject {
        subject: AgentId {
            value: value.to_owned(),
        }
        .into(),
    })
}

fn policy(hosts: &[&str]) -> MessageField<EgressPermissionPolicy, Inline<EgressPermissionPolicy>> {
    MessageField::some(EgressPermissionPolicy {
        permitted: hosts
            .iter()
            .map(|host| WireDestination {
                destination: EgressHost {
                    host: (*host).to_owned(),
                    port: 443,
                }
                .into(),
            })
            .collect(),
    })
}

fn genesis(command: &InitializeEgressPermission) -> EgressPermissionInitialized {
    EgressPermissionInitialized {
        subject: command.subject.clone(),
        policy: command.policy.clone(),
        provisioning_id: command.provisioning_id.clone(),
    }
}

#[test]
fn creates_replaces_clears_and_keeps_the_original_provisioning_receipt() {
    let subject = agent("agent-a");
    let init = InitializeEgressPermission {
        subject: subject.clone(),
        policy: policy(&["start.example"]),
        provisioning_id: Some("provisioning-42".to_owned()),
    };
    let initial = genesis(&init);
    let initialized = EgressPermissionEvent::Initialized(initial.clone());
    let creation = TestCase::<InitializeEgressHistory>::new()
        .given_no_history()
        .when(InitializeEgressHistory::new(init).expect("initialize"))
        .then([initialized.clone()]);
    assert_eq!(
        creation.stream_id(),
        parse_subject(subject.as_option()).unwrap().to_string()
    );

    let new_policy = policy(&["next.example"]);
    let set = EgressPermissionEvent::Set(EgressPermissionSet {
        subject: subject.clone(),
        policy: new_policy.clone(),
    });
    TestCase::<ChangeEgressHistory>::new()
        .given([initialized.clone()])
        .when(
            ChangeEgressHistory::replace(SetEgressPermission {
                subject: subject.clone(),
                policy: new_policy,
            })
            .expect("replace"),
        )
        .then([set.clone()]);

    let clear = EgressPermissionEvent::Cleared(EgressPermissionCleared {
        subject: subject.clone(),
    });
    TestCase::<ChangeEgressHistory>::new()
        .given([initialized.clone(), set.clone()])
        .when(
            ChangeEgressHistory::clear(ClearEgressPermission {
                subject: subject.clone(),
            })
            .expect("clear"),
        )
        .then([clear.clone()])
        .then_state(EgressPermissionState {
            genesis: Some(initial),
            policy: None,
        });
    TestCase::<ChangeEgressHistory>::new()
        .given([initialized, set, clear])
        .when(ChangeEgressHistory::clear(ClearEgressPermission { subject }).expect("clear again"))
        .then_error(EgressPermissionError::Unchanged);
}

#[test]
fn refuses_to_mutate_other_subjects_and_does_not_reemit_equal_destination_sets() {
    let subject = agent("agent-a");
    let initial = EgressPermissionEvent::Initialized(EgressPermissionInitialized {
        subject: subject.clone(),
        policy: policy(&["first.example", "second.example"]),
        provisioning_id: None,
    });
    TestCase::<ChangeEgressHistory>::new()
        .given([initial.clone()])
        .when(
            ChangeEgressHistory::replace(SetEgressPermission {
                subject,
                policy: policy(&["second.example", "first.example"]),
            })
            .expect("reordered destinations"),
        )
        .then_error(EgressPermissionError::Unchanged);
    TestCase::<ChangeEgressHistory>::new()
        .given([initial])
        .when(
            ChangeEgressHistory::clear(ClearEgressPermission {
                subject: agent("agent-b"),
            })
            .expect("another subject"),
        )
        .then_error(EgressPermissionError::SubjectMismatch);
}

#[test]
fn rejects_invalid_destination_sets_and_provisioning_origin() {
    for hosts in [&[][..], &["same.example", "same.example"], &["*.example"]] {
        let init = InitializeEgressPermission {
            subject: agent("agent-a"),
            policy: policy(hosts),
            provisioning_id: None,
        };
        assert!(matches!(
            InitializeEgressHistory::new(init),
            Err(EgressPermissionError::InvalidPolicy)
        ));
    }
    let init = InitializeEgressPermission {
        subject: MessageField::some(PolicySubject {
            subject: Some(
                NodeId {
                    value: "tenant-a".to_owned(),
                }
                .into(),
            ),
        }),
        policy: policy(&["start.example"]),
        provisioning_id: Some("provisioning-42".to_owned()),
    };
    assert!(matches!(
        InitializeEgressHistory::new(init),
        Err(EgressPermissionError::InvalidProvisioning)
    ));
}

#[test]
fn accepts_the_concrete_event_wire_contract_and_rejects_unknown_events() {
    let subject = agent("agent-a");
    let policy = policy(&["start.example"]);
    let events = [
        EgressPermissionEvent::Initialized(EgressPermissionInitialized {
            subject: subject.clone(),
            policy: policy.clone(),
            provisioning_id: None,
        }),
        EgressPermissionEvent::Set(EgressPermissionSet {
            subject: subject.clone(),
            policy,
        }),
        EgressPermissionEvent::Cleared(EgressPermissionCleared { subject }),
    ];
    for event in events {
        let name = event.event_type().expect("event name");
        let bytes = event.encode().expect("event bytes");
        assert!(matches!(
            EgressPermissionEvent::decode(EventData::new(name, &bytes)).expect("decode stored event"),
            Some(decoded) if decoded == event
        ));
    }
    assert!(matches!(
        EgressPermissionEvent::decode(EventData::new("unknown", &[])),
        Err(EventPayloadError::UnknownEventType { .. })
    ));
}

#[test]
fn dispatch_requires_the_original_revision_even_when_the_policy_is_already_equal() {
    futures::executor::block_on(async {
        let store = EgressTestStore(InMemoryStore::new());
        let subject = agent("agent-a");
        let initial = InitializeEgressHistory::new(InitializeEgressPermission {
            subject: subject.clone(),
            policy: policy(&["first.example"]),
            provisioning_id: None,
        })
        .expect("initialize");
        let first = initial
            .dispatch(&store, id("06cb32fc-74b3-4fa3-98f1-a5afbac9659c"))
            .await
            .expect("first revision");
        let replace = ChangeEgressHistory::replace(SetEgressPermission {
            subject,
            policy: policy(&["second.example"]),
        })
        .expect("replacement");
        let command_id = id("9b153d1a-2a59-4026-9a62-b8bc27741582");
        let second = replace
            .dispatch(&store, command_id, first)
            .await
            .expect("replacement revision");
        assert!(second > first);
        assert!(matches!(
            replace.dispatch(&store, command_id, first).await,
            Err(EgressPermissionDispatchError::RevisionConflict)
        ));
        let stale_clear = ChangeEgressHistory::clear(ClearEgressPermission {
            subject: agent("agent-a"),
        })
        .expect("clear");
        assert!(matches!(
            stale_clear
                .dispatch(&store, id("5a2f9853-7ca2-4e2b-87a1-8dbe4c5cb2f8"), first)
                .await,
            Err(EgressPermissionDispatchError::RevisionConflict)
        ));
        let unchanged = replace
            .dispatch(&store, id("2c5408f4-2b42-4639-acad-abf63c2055e4"), second)
            .await
            .expect("unchanged at the supplied revision");
        assert_eq!(unchanged, second);
        let current = store
            .read_stream(ReadStreamRequest {
                stream_id: replace.stream_id(),
                from: ReadFrom::Beginning,
            })
            .await
            .expect("current history");
        assert_eq!(current.events.len(), 2);
    });
}

fn id(value: &str) -> CommandId {
    value.parse().expect("command ID")
}

struct EgressTestStore(InMemoryStore);

impl StreamRead<Subject> for EgressTestStore {
    type Error = <InMemoryStore as StreamRead<str>>::Error;

    async fn read_stream(&self, request: ReadStreamRequest<'_, Subject>) -> Result<ReadStreamResponse, Self::Error> {
        self.0
            .read_stream(ReadStreamRequest {
                stream_id: request.stream_id.to_string().as_str(),
                from: request.from,
            })
            .await
    }
}

impl StreamAppend<Subject> for EgressTestStore {
    type Error = <InMemoryStore as StreamAppend<str>>::Error;

    async fn append_stream(
        &self,
        request: AppendStreamRequest<'_, Subject>,
    ) -> Result<AppendStreamResponse, Self::Error> {
        self.0
            .append_stream(AppendStreamRequest {
                stream_id: request.stream_id.to_string().as_str(),
                events: request.events,
                stream_write_precondition: request.stream_write_precondition,
            })
            .await
    }

    fn classify_append_failure(&self, error: &Self::Error) -> AppendFailure {
        <InMemoryStore as StreamAppend<str>>::classify_append_failure(&self.0, error)
    }
}
