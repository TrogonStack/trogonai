#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::num::NonZeroU64;

use trogon_decider::testing::assert_round_trips;
use trogon_decider::{Decider, EventData, EventDecode, Evolve, TestCase, WritePrecondition};

use super::*;
use crate::input::{
    AgentId, AnswerSessionInput, AnswerSessionInputParams, AttachmentId, CallerId, INPUT_HISTORY_LIMIT,
    INPUT_MAX_LIFETIME_MS, InputAnswered, InputError, InputEvent, InputRequested, InputScope, InputStreamId,
    InputWithdrawn, ManagedSessionId, PeerMessageId, PersonId, REVIEW_QUESTION, RequestId, RequestSessionInput,
    RequestSessionInputParams, ReviewChoice, SessionInputDecision, UnixMillis, WithdrawSessionInput,
};

fn scope() -> InputScope {
    InputScope {
        tenant_id: "tenant".into(),
        project_id: "shop".into(),
        team_id: "checkout".into(),
        agent_id: AgentId::new("sol").unwrap(),
        managed_session_id: ManagedSessionId::new("sess-1").unwrap(),
        caller_id: CallerId::new("caller-1").unwrap(),
        attachment_id: AttachmentId::new("att-1").unwrap(),
        peer_message_id: PeerMessageId::new("msg-1").unwrap(),
        request_id: RequestId::new("req-1").unwrap(),
    }
}

fn other_scope() -> InputScope {
    InputScope {
        request_id: RequestId::new("req-other").unwrap(),
        ..scope()
    }
}

fn stream() -> InputStreamId {
    InputStreamId::try_from(scope()).unwrap()
}

fn request_cmd(now: u64, expires: u64) -> RequestSessionInput {
    RequestSessionInput::new(RequestSessionInputParams {
        stream: stream(),
        now: UnixMillis::new(now),
        expires_at: UnixMillis::new(expires),
    })
}

fn requested(now: u64, expires: u64) -> InputEvent {
    InputEvent::Requested(InputRequested {
        scope: scope(),
        revision: 1,
        requested_at: UnixMillis::new(now),
        expires_at: UnixMillis::new(expires),
    })
}

fn answer_cmd(revision: u64, person: &str, decision: SessionInputDecision, now: u64) -> AnswerSessionInput {
    AnswerSessionInput::new(AnswerSessionInputParams {
        stream: stream(),
        expected_revision: NonZeroU64::new(revision).unwrap(),
        person_id: PersonId::new(person).unwrap(),
        authorized: true,
        decision,
        now: UnixMillis::new(now),
    })
}

fn answered(person: &str, decision: SessionInputDecision, at: u64) -> InputEvent {
    InputEvent::Answered(InputAnswered {
        scope: scope(),
        revision: 2,
        person_id: PersonId::new(person).unwrap(),
        decision,
        decided_at: UnixMillis::new(at),
    })
}

fn withdraw_cmd(revision: u64, now: u64) -> WithdrawSessionInput {
    WithdrawSessionInput::new(
        stream(),
        NonZeroU64::new(revision).unwrap(),
        CallerId::new("caller-1").unwrap(),
        AttachmentId::new("att-1").unwrap(),
        UnixMillis::new(now),
    )
}

#[test]
fn fixed_question_and_choices_are_non_sensitive() {
    assert_eq!(REVIEW_QUESTION, "Which review should run next?");
    assert_eq!(
        ReviewChoice::ALL,
        [
            ReviewChoice::Correctness,
            ReviewChoice::Security,
            ReviewChoice::Performance
        ]
    );
    assert_eq!(INPUT_HISTORY_LIMIT.get(), 2);
}

#[test]
fn request_answer_round_trips_and_rejects_illegal_replay() {
    assert_eq!(
        RequestSessionInput::WRITE_PRECONDITION,
        WritePrecondition::StreamUnchanged
    );

    TestCase::<RequestSessionInput>::new()
        .given_no_history()
        .when(request_cmd(100, 100 + 60_000))
        .then([requested(100, 100 + 60_000)]);

    let history = [requested(100, 100 + 60_000)];
    TestCase::<AnswerSessionInput>::new()
        .given(history.clone())
        .when(answer_cmd(1, "ada", SessionInputDecision::Correctness, 150))
        .then([answered("ada", SessionInputDecision::Correctness, 150)]);

    let closed = [
        requested(100, 100 + 60_000),
        answered("ada", SessionInputDecision::Correctness, 150),
    ];
    TestCase::<AnswerSessionInput>::new()
        .given(closed.clone())
        .when(answer_cmd(1, "ada", SessionInputDecision::Correctness, 150))
        .then_error(InputError::Idempotent);
    TestCase::<AnswerSessionInput>::new()
        .given(closed.clone())
        .when(answer_cmd(1, "ada", SessionInputDecision::Security, 150))
        .then_error(InputError::Conflict);
    TestCase::<AnswerSessionInput>::new()
        .given(closed)
        .when(answer_cmd(1, "bea", SessionInputDecision::Correctness, 160))
        .then_error(InputError::Conflict);

    assert_round_trips(requested(100, 100 + 60_000));
    assert_round_trips(answered("ada", SessionInputDecision::Correctness, 150));
}

#[test]
fn later_now_is_idempotent_and_cannot_resurrect_expiry() {
    let closed = [
        requested(100, 100 + 60_000),
        answered("ada", SessionInputDecision::Correctness, 150),
    ];
    TestCase::<AnswerSessionInput>::new()
        .given(closed.clone())
        .when(answer_cmd(1, "ada", SessionInputDecision::Correctness, 999))
        .then_error(InputError::Idempotent);
    TestCase::<AnswerSessionInput>::new()
        .given(closed)
        .when(answer_cmd(2, "ada", SessionInputDecision::Correctness, 999))
        .then_error(InputError::StaleRevision);

    let pending = [requested(100, 200)];
    assert_eq!(
        InputState::replay(&stream(), &pending)
            .unwrap()
            .status_at(UnixMillis::new(200)),
        InputStatus::Expired
    );
    TestCase::<AnswerSessionInput>::new()
        .given(pending)
        .when(answer_cmd(1, "ada", SessionInputDecision::Performance, 500))
        .then_error(InputError::Expired);
}

#[test]
fn exclusive_expiry_and_overlong_lifetime_reject_on_replay() {
    assert_eq!(
        InputState::default().evolve(&InputEvent::Answered(InputAnswered {
            scope: scope(),
            revision: 2,
            person_id: PersonId::new("ada").unwrap(),
            decision: SessionInputDecision::Security,
            decided_at: UnixMillis::new(150),
        })),
        Err(InputError::MissingInput)
    );

    let pending = InputState::default().evolve(&requested(100, 200)).unwrap();
    assert_eq!(
        pending.clone().evolve(&InputEvent::Answered(InputAnswered {
            scope: scope(),
            revision: 2,
            person_id: PersonId::new("ada").unwrap(),
            decision: SessionInputDecision::Security,
            decided_at: UnixMillis::new(200),
        })),
        Err(InputError::Expired)
    );
    assert_eq!(
        pending.evolve(&InputEvent::Answered(InputAnswered {
            scope: scope(),
            revision: 2,
            person_id: PersonId::new("ada").unwrap(),
            decision: SessionInputDecision::Security,
            decided_at: UnixMillis::new(50),
        })),
        Err(InputError::InvalidExpiry)
    );

    assert_eq!(
        InputState::default().evolve(&requested(100, 100 + INPUT_MAX_LIFETIME_MS + 1)),
        Err(InputError::InvalidExpiry)
    );
    assert_eq!(
        InputState::default().evolve(&InputEvent::Withdrawn(InputWithdrawn {
            scope: scope(),
            revision: 2,
            withdrawn_at: UnixMillis::new(50),
        })),
        Err(InputError::MissingInput)
    );

    let live = InputState::default().evolve(&requested(100, 200)).unwrap();
    assert_eq!(
        live.evolve(&InputEvent::Withdrawn(InputWithdrawn {
            scope: scope(),
            revision: 2,
            withdrawn_at: UnixMillis::new(50),
        })),
        Err(InputError::InvalidExpiry)
    );
}

#[test]
fn withdraw_retries_require_scope_and_original_revision() {
    let history = [requested(100, 100 + 60_000)];
    TestCase::<WithdrawSessionInput>::new()
        .given(history.clone())
        .when(withdraw_cmd(1, 120))
        .then([InputEvent::Withdrawn(InputWithdrawn {
            scope: scope(),
            revision: 2,
            withdrawn_at: UnixMillis::new(120),
        })]);

    let closed = [
        requested(100, 100 + 60_000),
        InputEvent::Withdrawn(InputWithdrawn {
            scope: scope(),
            revision: 2,
            withdrawn_at: UnixMillis::new(120),
        }),
    ];
    TestCase::<WithdrawSessionInput>::new()
        .given(closed.clone())
        .when(withdraw_cmd(1, 999))
        .then_error(InputError::Idempotent);
    TestCase::<WithdrawSessionInput>::new()
        .given(closed)
        .when(withdraw_cmd(2, 999))
        .then_error(InputError::StaleRevision);

    TestCase::<WithdrawSessionInput>::new()
        .given(history.clone())
        .when(WithdrawSessionInput::new(
            stream(),
            NonZeroU64::MIN,
            CallerId::new("other").unwrap(),
            AttachmentId::new("att-1").unwrap(),
            UnixMillis::new(120),
        ))
        .then_error(InputError::WrongCaller);

    TestCase::<RequestSessionInput>::new()
        .given(history)
        .when(request_cmd(100, 100 + 60_000))
        .then_error(InputError::Idempotent);
}

#[test]
fn cross_scope_and_empty_ids_are_rejected() {
    let pending = InputState::default().evolve(&requested(100, 200)).unwrap();
    assert_eq!(
        pending.evolve(&InputEvent::Answered(InputAnswered {
            scope: other_scope(),
            revision: 2,
            person_id: PersonId::new("ada").unwrap(),
            decision: SessionInputDecision::Correctness,
            decided_at: UnixMillis::new(150),
        })),
        Err(InputError::WrongStream)
    );

    assert!(serde_json::from_str::<PersonId>("\"\"").is_err());
    assert!(
        serde_json::from_str::<InputScope>(
            r#"{
                "tenant_id":"",
                "project_id":"shop",
                "team_id":"checkout",
                "agent_id":"sol",
                "managed_session_id":"sess-1",
                "caller_id":"caller-1",
                "attachment_id":"att-1",
                "peer_message_id":"msg-1",
                "request_id":"req-1"
            }"#
        )
        .is_err()
    );
    assert!(
        serde_json::from_str::<InputRequested>(
            r#"{
                "scope":{
                    "tenant_id":"tenant",
                    "project_id":"shop",
                    "team_id":"checkout",
                    "agent_id":"sol",
                    "managed_session_id":"sess-1",
                    "caller_id":"caller-1",
                    "attachment_id":"att-1",
                    "peer_message_id":"msg-1",
                    "request_id":"req-1"
                },
                "revision":1,
                "requested_at":100,
                "expires_at":200,
                "extra":true
            }"#
        )
        .is_err()
    );
    assert!(
        serde_json::from_str::<InputAnswered>(
            r#"{
                "scope":{
                    "tenant_id":"tenant",
                    "project_id":"shop",
                    "team_id":"checkout",
                    "agent_id":"sol",
                    "managed_session_id":"sess-1",
                    "caller_id":"caller-1",
                    "attachment_id":"att-1",
                    "peer_message_id":"msg-1",
                    "request_id":"req-1"
                },
                "revision":2,
                "person_id":"",
                "decision":"correctness",
                "decided_at":150
            }"#
        )
        .is_err()
    );

    let payload = InputAnswered {
        scope: scope(),
        revision: 2,
        person_id: PersonId::new("ada").unwrap(),
        decision: SessionInputDecision::Correctness,
        decided_at: UnixMillis::new(150),
    };
    let encoded = serde_json::to_vec(&payload).unwrap();
    let decoded = InputEvent::decode(EventData::new("trogonai.teams.input.v1alpha1.InputAnswered", &encoded)).unwrap();
    assert_eq!(
        decoded,
        trogon_decider::EventDecodeOutcome::Decoded(InputEvent::Answered(payload))
    );
}

#[test]
fn unauthorized_person_bounded_lifetime_and_history_cap() {
    TestCase::<AnswerSessionInput>::new()
        .given([requested(100, 100 + 60_000)])
        .when(AnswerSessionInput::new(AnswerSessionInputParams {
            stream: stream(),
            expected_revision: NonZeroU64::MIN,
            person_id: PersonId::new("ada").unwrap(),
            authorized: false,
            decision: SessionInputDecision::Security,
            now: UnixMillis::new(110),
        }))
        .then_error(InputError::UnauthorizedPerson);

    TestCase::<RequestSessionInput>::new()
        .given_no_history()
        .when(request_cmd(100, 100 + INPUT_MAX_LIFETIME_MS + 1))
        .then_error(InputError::InvalidExpiry);

    let closed = [
        requested(100, 160_000),
        answered("ada", SessionInputDecision::Decline, 110),
    ];
    let state = InputState::replay(&stream(), &closed).unwrap();
    assert_eq!(state.revision(), Some(2));
    assert_eq!(
        state.next_revision(&stream(), NonZeroU64::new(2).unwrap()),
        Err(InputError::HistoryLimit)
    );
    assert_eq!(state.status_at(UnixMillis::new(1_000)), InputStatus::Declined);
}

#[test]
fn empty_stream_scope_is_rejected_by_try_from() {
    assert_eq!(
        InputStreamId::try_from(InputScope {
            tenant_id: String::new(),
            ..scope()
        }),
        Err(InputError::InvalidScope)
    );
}
