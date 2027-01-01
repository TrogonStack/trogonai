//! Direct, non-delegated model checks for the local host. A ceiling only narrows
//! the independently authorized connection and its pinned catalog model.

use std::time::SystemTime;

use crate::constants;

use async_nats::jetstream;
use buffa::{Message as _, MessageField, MessageName as _};
use trogon_decider_nats::{
    JetStreamStore, StreamStoreError, StreamSubject, StreamSubjectResolver, SubjectScope, SubjectState, ensure_bucket,
    ensure_stream, require_protected_history, subject_current_position,
};
use trogon_decider_runtime::{
    Active, CommandId, Decider, DeciderRuntime, Decision, EventData, EventDecode, EventEncode, EventIdentity,
    EventPayloadError, EventType, Evolve, Native, ReadFrom, ReadStreamRequest, ReplayLimit, StreamPosition, StreamRead,
    Terminal, TerminalCheck, WritePrecondition,
};
use trogon_policy_eval::{
    Action, AgentId, Chain, Effective, EnforcementMode, Evaluator, InMemoryPolicyView, ModelCeiling, ModelId, Phase,
    PolicySnapshot, Request, StalenessBudget, Subject,
};
use trogonai_identity_proto::trogonai::{
    agents::agents::v1alpha1 as agents,
    policy::subjects::v1alpha1::{PolicySubject, policy_subject},
};
use trogonai_policy_proto::model_ceilings::v1alpha1::{
    ModelCeilingCleared, ModelCeilingPolicy, ModelCeilingSet, ModelMatcher, SetModelCeiling, model_matcher,
};

#[derive(Clone)]
struct Subjects(SubjectScope);

#[derive(Debug, thiserror::Error)]
enum ResolveError {
    #[error(transparent)]
    Invalid(#[from] async_nats::SubjectError),
    #[error(transparent)]
    History(#[from] StreamStoreError),
}

impl StreamSubjectResolver<AgentId> for Subjects {
    type Error = ResolveError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.0)
    }

    async fn resolve_subject_state(
        &self,
        stream: &jetstream::stream::Stream,
        agent: &AgentId,
    ) -> Result<SubjectState, Self::Error> {
        let subject = StreamSubject::new(format!("{}agent.{}", self.0.as_prefix(), hex::encode(agent.as_str())))?;
        let current_position = subject_current_position(stream, &subject).await?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}

#[derive(Clone, Debug)]
enum Event {
    Set(ModelCeilingSet),
    Cleared(ModelCeilingCleared),
}

type WireError = EventPayloadError<buffa::DecodeError>;

impl EventIdentity for Event {}

impl EventType for Event {
    type Error = WireError;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        Ok(match self {
            Self::Set(_) => ModelCeilingSet::FULL_NAME,
            Self::Cleared(_) => ModelCeilingCleared::FULL_NAME,
        })
    }
}

impl EventEncode for Event {
    type Error = WireError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        Ok(match self {
            Self::Set(event) => event.encode_to_vec(),
            Self::Cleared(event) => event.encode_to_vec(),
        })
    }
}

impl EventDecode for Event {
    type Error = WireError;

    fn decode(data: EventData<'_>) -> Result<Option<Self>, Self::Error> {
        match data.event_type {
            ModelCeilingSet::FULL_NAME => ModelCeilingSet::decode_from_slice(data.payload).map(Self::Set),
            ModelCeilingCleared::FULL_NAME => ModelCeilingCleared::decode_from_slice(data.payload).map(Self::Cleared),
            other => return Err(EventPayloadError::unknown_event_type(other)),
        }
        .map(Some)
        .map_err(EventPayloadError::Decode)
    }
}

#[derive(Default, Debug, Clone)]
enum State {
    #[default]
    Missing,
    Recorded {
        agent: AgentId,
        model: Option<ModelId>,
    },
}

#[derive(Debug, thiserror::Error)]
enum InvalidError {
    #[error("model ceiling has a missing or mismatched agent")]
    Agent,
    #[error("local model ceiling requires exactly one catalog model")]
    Policy,
    #[error("model ceiling change does not match current state")]
    Transition,
}

impl Terminal for State {
    type Reason = std::convert::Infallible;

    fn terminal_reason(_: TerminalCheck<Self>) -> Option<Self::Reason> {
        None
    }
}

impl State {
    fn require_change(&self, agent: &AgentId, model: Option<&ModelId>) -> Result<(), InvalidError> {
        match self {
            Self::Missing if model.is_none() => Err(InvalidError::Transition),
            Self::Recorded { agent: current, .. } if current != agent => Err(InvalidError::Agent),
            Self::Recorded { model: current, .. } if current.as_ref() == model => Err(InvalidError::Transition),
            _ => Ok(()),
        }
    }
}

impl Evolve<Event> for State {
    type Error = InvalidError;

    fn evolve(self, event: &Event) -> Result<Self, Self::Error> {
        let (subject, model) = match event {
            Event::Set(event) => {
                let policy = event.policy.as_option().ok_or(InvalidError::Policy)?;
                let [matcher] = policy.within.as_slice() else {
                    return Err(InvalidError::Policy);
                };
                (
                    event.subject.as_option(),
                    Some(ModelId::try_from(matcher).map_err(|_| InvalidError::Policy)?),
                )
            }
            Event::Cleared(event) => (event.subject.as_option(), None),
        };
        let Subject::Agent(agent) =
            Subject::try_from(subject.ok_or(InvalidError::Agent)?).map_err(|_| InvalidError::Agent)?
        else {
            return Err(InvalidError::Agent);
        };
        self.require_change(&agent, model.as_ref())?;
        Ok(Self::Recorded { agent, model })
    }
}

fn assignment(agent: &AgentId, model: &ModelId) -> SetModelCeiling {
    SetModelCeiling {
        subject: MessageField::some(PolicySubject {
            subject: Some(policy_subject::Subject::AgentId(Box::new(agents::AgentId {
                value: agent.as_str().into(),
            }))),
        }),
        policy: MessageField::some(ModelCeilingPolicy {
            within: vec![ModelMatcher {
                matcher: Some(model_matcher::Matcher::ModelId(model.as_str().into())),
            }],
        }),
    }
}

struct Set<const FIRST: bool> {
    agent: AgentId,
    model: ModelId,
}

impl<const FIRST: bool> Decider for Set<FIRST> {
    type StreamId = AgentId;
    type State = State;
    type Event = Event;
    type DecideError = InvalidError;

    const WRITE_PRECONDITION: WritePrecondition = if FIRST {
        WritePrecondition::NoStream
    } else {
        WritePrecondition::StreamUnchanged
    };

    fn stream_id(&self) -> &AgentId {
        &self.agent
    }

    fn decide(state: Active<State>, change: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let state = state.into_state();
        if FIRST != matches!(state, State::Missing) {
            return Err(InvalidError::Transition);
        }
        state.require_change(&change.agent, Some(&change.model))?;
        let command = assignment(&change.agent, &change.model);
        Ok(Decision::event(Event::Set(ModelCeilingSet {
            subject: command.subject,
            policy: command.policy,
        })))
    }
}

#[derive(Clone)]
pub struct ModelPolicy {
    store: JetStreamStore<Subjects>,
}

impl ModelPolicy {
    pub async fn open(js: jetstream::Context) -> Result<Self, ()> {
        let scope = SubjectScope::new("policy.model_ceilings").map_err(|_| ())?;
        let stream = ensure_stream(
            &js,
            jetstream::stream::Config {
                name: "MODEL_CEILINGS".into(),
                subjects: vec![scope.pattern()],
                allow_atomic_publish: true,
                deny_delete: true,
                deny_purge: true,
                ..Default::default()
            },
        )
        .await
        .map_err(|_| ())?;
        let config = &stream.cached_info().config;
        require_protected_history(config).map_err(|_| ())?;
        if config.subjects != [scope.pattern()]
            || config.mirror.is_some()
            || config.sources.as_ref().is_some_and(|sources| !sources.is_empty())
            || config.republish.is_some()
        {
            return Err(());
        }
        let snapshots = ensure_bucket(
            &js,
            jetstream::kv::Config {
                bucket: "MODEL_CEILING_SNAPSHOTS".into(),
                history: 1,
                ..Default::default()
            },
        )
        .await
        .map_err(|_| ())?;
        Ok(Self {
            store: JetStreamStore::builder(js, stream, snapshots).with_subject_resolver(Subjects(scope)),
        })
    }

    async fn load(&self, agent: &AgentId) -> Result<(State, Option<StreamPosition>), ()> {
        let history = self
            .store
            .read_stream_bounded(
                ReadStreamRequest {
                    stream_id: agent,
                    from: ReadFrom::Beginning,
                },
                constants::MAX_EVENTS + 1,
            )
            .await
            .map_err(|_| ())?;
        if history.events.len() as u64 > constants::MAX_EVENTS
            || history.events.last().map(|event| event.stream_position) != history.current_position
        {
            return Err(());
        }
        let mut state = State::Missing;
        for event in history.events {
            let Some(event) = event.decode::<Event>().map_err(|_| ())? else {
                return Err(());
            };
            state = state.evolve(&event).map_err(|_| ())?;
        }
        if matches!(&state, State::Recorded { agent: found, .. } if found != agent) {
            return Err(());
        }
        Ok((state, history.current_position))
    }

    pub async fn pin(&self, agent: &str) -> Result<ModelId, ()> {
        let agent = AgentId::new(agent).map_err(|_| ())?;
        match self.load(&agent).await? {
            (State::Recorded { model: Some(model), .. }, Some(_)) => Ok(model),
            _ => Err(()),
        }
    }

    /// The owner and registered Agent must have been verified by the provisioning caller.
    pub async fn set(&self, agent: &str, model: &str) -> Result<(), ()> {
        let agent = AgentId::new(agent).map_err(|_| ())?;
        let model = ModelId::new(model).map_err(|_| ())?;
        let (state, revision) = self.load(&agent).await?;
        match revision {
            None => self.dispatch(Set::<true> { agent, model }, None).await,
            Some(position) => {
                if let State::Recorded {
                    model: Some(current), ..
                } = state
                    && current == model
                {
                    let current = self
                        .store
                        .subject_resolver()
                        .resolve_subject_state(self.store.events_stream(), &agent)
                        .await
                        .map_err(|_| ())?;
                    return (current.current_position == Some(position)).then_some(()).ok_or(());
                }
                self.dispatch(Set::<false> { agent, model }, Some(position)).await
            }
        }
    }

    async fn dispatch<const FIRST: bool>(
        &self,
        change: Set<FIRST>,
        revision: Option<StreamPosition>,
    ) -> Result<(), ()> {
        let mut key = SetModelCeiling::FULL_NAME.as_bytes().to_vec();
        key.extend(revision.map_or(0, StreamPosition::as_u64).to_be_bytes());
        key.extend(assignment(&change.agent, &change.model).encode_to_vec());
        DeciderRuntime::new(&self.store, Native)
            .with_replay_limit(ReplayLimit::try_new(constants::MAX_EVENTS - 1).map_err(|_| ())?)
            .execute(&change)
            .with_command_id(CommandId::derive(&uuid::Uuid::NAMESPACE_URL, &key))
            .with_expected_revision(revision)
            .await
            .map(|_| ())
            .map_err(|_| ())
    }

    pub async fn admits(&self, agent: &str, model: &str) -> Result<bool, ()> {
        let agent = AgentId::new(agent).map_err(|_| ())?;
        let model = ModelId::new(model).map_err(|_| ())?;
        let as_of = SystemTime::now();
        let (state, revision) = self.load(&agent).await?;
        // This route requires an explicit pin. The general evaluator treats absence as unbounded.
        let (State::Recorded { model: Some(pin), .. }, Some(position)) = (state, revision) else {
            return Ok(false);
        };
        let snapshot = PolicySnapshot::builder(as_of)
            .model_ceiling(agent.clone(), position.as_u64(), ModelCeiling::new([pin]))
            .build();
        Ok(evaluate(snapshot, agent, model))
    }
}

fn evaluate(snapshot: PolicySnapshot, agent: AgentId, model: ModelId) -> bool {
    let request = Request::without_delegation(
        Chain::starting_with(agent.into(), []),
        Action::ModelUse { model },
        Phase::ProtectedAction,
    );
    let evaluator = Evaluator::new(EnforcementMode::Enforce, StalenessBudget::default());
    let decision = evaluator.evaluate(&InMemoryPolicyView::new(snapshot), &request, &[], SystemTime::now());
    matches!(decision.effective(), Effective::Admit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use trogon_decider_nats::append_stream;
    use trogon_decider_runtime::{DecisionError, Event as Envelope, EventId, Headers};
    use trogon_decider_testing::evaluate_decision;
    use trogon_nats::test_support::JetStreamTestServer;

    fn agent() -> AgentId {
        AgentId::new("agent.a").unwrap()
    }

    fn model() -> ModelId {
        ModelId::new("catalog-a").unwrap()
    }

    fn set(agent: &AgentId) -> ModelCeilingSet {
        let command = assignment(agent, &model());
        ModelCeilingSet {
            subject: command.subject,
            policy: command.policy,
        }
    }

    #[test]
    fn requires_exact_model_and_fresh_policy() {
        let snapshot = |as_of| {
            PolicySnapshot::builder(as_of)
                .model_ceiling(agent(), 33u64, ModelCeiling::new([model()]))
                .build()
        };
        assert!(evaluate(snapshot(SystemTime::now()), agent(), model()));
        assert!(!evaluate(
            snapshot(SystemTime::now()),
            agent(),
            ModelId::new("catalog-b").unwrap()
        ));
        assert!(!evaluate(snapshot(SystemTime::UNIX_EPOCH), agent(), model()));
    }

    #[test]
    fn refuses_corrupt_history_and_unrecognized_transitions() {
        let changed = set(&agent());
        let cleared = Event::Cleared(ModelCeilingCleared {
            subject: changed.subject.clone(),
        });
        assert!(State::Missing.evolve(&cleared).is_err());
        let first = State::Missing.evolve(&Event::Set(changed.clone())).unwrap();
        let foreign = Event::Set(set(&AgentId::new("agent.b").unwrap()));
        assert!(first.clone().evolve(&foreign).is_err());
        let empty = first.evolve(&cleared).unwrap();
        assert!(empty.clone().evolve(&cleared).is_err());
        assert!(empty.evolve(&Event::Set(changed.clone())).is_ok());
        let mut bad = changed.clone();
        bad.policy = MessageField::some(ModelCeilingPolicy { within: vec![] });
        assert!(State::Missing.evolve(&Event::Set(bad)).is_err());
        let mut wide = changed.clone();
        wide.policy = MessageField::some(ModelCeilingPolicy {
            within: vec![changed.policy.within[0].clone(); 2],
        });
        assert!(State::Missing.evolve(&Event::Set(wide)).is_err());
        assert!(Event::decode(EventData::new("other", &[])).is_err());
        assert!(Event::decode(EventData::new(ModelCeilingSet::FULL_NAME, &[0xff])).is_err());
        let mismatch = Set::<false> {
            agent: AgentId::new("agent.b").unwrap(),
            model: model(),
        };
        let recorded = State::Missing.evolve(&Event::Set(changed)).unwrap();
        assert!(matches!(
            evaluate_decision(recorded, &mismatch),
            Err(DecisionError::Rejected(InvalidError::Agent))
        ));
    }

    async fn append(policy: &ModelPolicy, event: Event) {
        let store = &policy.store;
        let current = store
            .subject_resolver()
            .resolve_subject_state(store.events_stream(), &agent())
            .await
            .unwrap();
        let envelope = Envelope {
            id: EventId::new(uuid::Uuid::new_v4()),
            r#type: event.event_type().unwrap().into(),
            content: event.encode().unwrap(),
            headers: Headers::new(),
        };
        append_stream(
            store.as_jetstream(),
            current.subject,
            Some(current.current_position.map_or(0, StreamPosition::as_u64)),
            &[envelope],
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    #[ignore = "requires Docker"]
    async fn persists_rechecks_and_fences_each_agent_history() {
        let server = JetStreamTestServer::start().await;
        let js = server.jetstream().await;
        let policy = ModelPolicy::open(js.clone()).await.unwrap();
        let a = agent();
        let id = a.as_str();
        assert!(!policy.admits(id, "catalog-a").await.unwrap());
        assert!(policy.pin(id).await.is_err());
        assert!(policy.set("", "catalog-a").await.is_err());
        assert!(policy.set(id, "bad model").await.is_err());
        policy.set(id, "catalog-a").await.unwrap();
        let (_, version) = policy.load(&a).await.unwrap();
        policy.set(id, "catalog-a").await.unwrap();
        assert_eq!(version, policy.load(&a).await.unwrap().1);
        let reopened = ModelPolicy::open(js).await.unwrap();
        assert_eq!(reopened.pin(id).await.unwrap(), model());
        assert!(reopened.admits(id, "catalog-a").await.unwrap());
        assert!(!reopened.admits("agent.b", "catalog-a").await.unwrap());
        assert!(!reopened.admits(id, "catalog-b").await.unwrap());
        reopened.set(id, "catalog-b").await.unwrap();
        let stale = Set::<false> {
            agent: a.clone(),
            model: model(),
        };
        assert!(policy.dispatch(stale, version).await.is_err());
        assert!(!policy.admits(id, "catalog-a").await.unwrap());
        assert!(policy.admits(id, "catalog-b").await.unwrap());
        append(
            &policy,
            Event::Cleared(ModelCeilingCleared {
                subject: set(&a).subject,
            }),
        )
        .await;
        assert!(!reopened.admits(id, "catalog-b").await.unwrap());
        policy.set(id, "catalog-a").await.unwrap();
        assert!(reopened.admits(id, "catalog-a").await.unwrap());
        append(&policy, Event::Set(set(&AgentId::new("agent.b").unwrap()))).await;
        assert!(reopened.admits(id, "catalog-a").await.is_err());
    }

    #[tokio::test]
    #[ignore = "requires Docker"]
    async fn rejects_unprotected_stream_and_foreign_first_event() {
        let server = JetStreamTestServer::start().await;
        let js = server.jetstream().await;
        js.create_stream(jetstream::stream::Config {
            name: "MODEL_CEILINGS".into(),
            subjects: vec!["policy.model_ceilings.>".into()],
            allow_atomic_publish: true,
            ..Default::default()
        })
        .await
        .unwrap();
        assert!(ModelPolicy::open(js.clone()).await.is_err());
        js.delete_stream("MODEL_CEILINGS").await.unwrap();
        let policy = ModelPolicy::open(js).await.unwrap();
        append(&policy, Event::Set(set(&AgentId::new("agent.b").unwrap()))).await;
        assert!(policy.admits(agent().as_str(), "catalog-a").await.is_err());
    }
}
