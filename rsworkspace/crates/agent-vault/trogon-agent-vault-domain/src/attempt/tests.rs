use trogon_decider::Evolve;
use trogon_decider_testing::TestCase;
use trogonai_agent_vault_proto::v1alpha1;

use super::*;
use crate::domain::{
    AttemptId, DispatchId, ItemId, ItemKind, LeaseId, Origin, ProcessorChargeRef, UseFailureReason, UseKind,
    VariableName, Website,
};
use crate::evidence::{EvidenceError, UseEvidence};
use crate::test_support::*;

fn request(
    attempt_id: &AttemptId,
    id: &ItemId,
    kind: ItemKind,
    events: Vec<v1alpha1::VaultItemEvent>,
) -> RequestVaultItemUse {
    RequestVaultItemUse {
        attempt_id: attempt_id.clone(),
        evidence: use_evidence(id, kind, events),
        session_id: session(),
        charge: (kind == ItemKind::PaymentCard).then(|| usd(1250)),
        origin: None,
        submit: false,
    }
}

fn origin(raw: &str) -> Origin {
    Origin::parse(raw).unwrap()
}

fn website() -> Website {
    Website::parse("login.example.com").unwrap()
}

fn env_event(case: impl Into<trogonai_agent_vault_proto::VaultUseAttemptEventCase>) -> v1alpha1::VaultUseAttemptEvent {
    attempt_event(case)
}

fn bound(a: &AttemptId, id: &ItemId) -> v1alpha1::VaultUseAttemptEvent {
    env_event(v1alpha1::EnvironmentSecretBound {
        attempt_id: a.to_proto().into(),
        item_id: id.to_proto().into(),
        variable_name: "OPENAI_API_KEY".to_string(),
        lease_id: "lease-1".to_string(),
    })
}

fn bind_failed(a: &AttemptId, id: &ItemId, reason: UseFailureReason) -> v1alpha1::VaultUseAttemptEvent {
    env_event(v1alpha1::EnvironmentSecretBindFailed {
        attempt_id: a.to_proto().into(),
        item_id: id.to_proto().into(),
        reason: reason.to_proto(),
    })
}

fn filled(a: &AttemptId, id: &ItemId) -> v1alpha1::VaultUseAttemptEvent {
    env_event(v1alpha1::ContactFilled {
        attempt_id: a.to_proto().into(),
        item_id: id.to_proto().into(),
    })
}

fn charged(a: &AttemptId, id: &ItemId) -> v1alpha1::VaultUseAttemptEvent {
    env_event(v1alpha1::PaymentCardCharged {
        attempt_id: a.to_proto().into(),
        item_id: id.to_proto().into(),
        processor_charge_ref: "charge-1".to_string(),
        amount: usd(2500).to_proto().into(),
    })
}

fn charge_failed(a: &AttemptId, id: &ItemId, reason: UseFailureReason) -> v1alpha1::VaultUseAttemptEvent {
    env_event(v1alpha1::PaymentCardChargeFailed {
        attempt_id: a.to_proto().into(),
        item_id: id.to_proto().into(),
        reason: reason.to_proto(),
    })
}

fn fill_failed(a: &AttemptId, id: &ItemId, reason: UseFailureReason) -> v1alpha1::VaultUseAttemptEvent {
    env_event(v1alpha1::ContactFillFailed {
        attempt_id: a.to_proto().into(),
        item_id: id.to_proto().into(),
        reason: reason.to_proto(),
    })
}

#[test]
fn bot_requests_each_kind_of_use() {
    let a = attempt(1);
    let login = item(1);
    TestCase::<RequestVaultItemUse>::new()
        .given_no_history()
        .when(request(&a, &login, ItemKind::Login, active_login(&login)))
        .then([started(&a, &login, UseKind::LoginSignIn)]);
    let env = item(2);
    TestCase::<RequestVaultItemUse>::new()
        .given_no_history()
        .when(request(
            &a,
            &env,
            ItemKind::EnvironmentSecret,
            active_env(&env, "OPENAI_API_KEY"),
        ))
        .then([started(&a, &env, UseKind::EnvironmentBind)]);
}

#[test]
fn a_card_charge_carries_its_amount_on_the_event() {
    let a = attempt(1);
    let card = item(3);
    TestCase::<RequestVaultItemUse>::new()
        .given_no_history()
        .when(request(&a, &card, ItemKind::PaymentCard, active_card(&card)))
        .then([started(&a, &card, UseKind::CardCharge)]);
}

#[test]
fn a_card_charge_without_an_amount_is_refused() {
    let a = attempt(1);
    let card = item(3);
    let mut command = request(&a, &card, ItemKind::PaymentCard, active_card(&card));
    command.charge = None;
    TestCase::<RequestVaultItemUse>::new()
        .given_no_history()
        .when(command)
        .then_error(RequestVaultItemUseError::ChargeRequired);
}

#[test]
fn another_use_with_an_amount_is_refused() {
    let a = attempt(1);
    let login = item(1);
    let mut command = request(&a, &login, ItemKind::Login, active_login(&login));
    command.charge = Some(usd(100));
    TestCase::<RequestVaultItemUse>::new()
        .given_no_history()
        .when(command)
        .then_error(RequestVaultItemUseError::ChargeNotApplicable {
            use_kind: "login_sign_in",
        });
}

#[test]
fn a_contact_fill_carries_the_origin_on_the_event() {
    let a = attempt(1);
    let contact = item(4);
    let mut command = request(&a, &contact, ItemKind::Contact, active_contact(&contact));
    command.origin = Some(origin("https://Shop.Example.com:443"));
    TestCase::<RequestVaultItemUse>::new()
        .given_no_history()
        .when(command)
        .then([started_on(
            &a,
            &contact,
            UseKind::ContactFill,
            "https://shop.example.com",
        )]);
}

#[test]
fn a_contact_fill_without_an_origin_is_refused() {
    let a = attempt(1);
    let contact = item(4);
    TestCase::<RequestVaultItemUse>::new()
        .given_no_history()
        .when(request(&a, &contact, ItemKind::Contact, active_contact(&contact)))
        .then_error(RequestVaultItemUseError::OriginRequired);
}

#[test]
fn a_login_may_repeat_its_own_origin() {
    let a = attempt(1);
    let login = item(1);
    let mut command = request(&a, &login, ItemKind::Login, active_login(&login));
    command.origin = Some(origin("https://login.example.com"));
    TestCase::<RequestVaultItemUse>::new()
        .given_no_history()
        .when(command)
        .then([started_on(
            &a,
            &login,
            UseKind::LoginSignIn,
            "https://login.example.com",
        )]);
}

#[test]
fn a_login_use_naming_another_origin_is_refused() {
    let a = attempt(1);
    let login = item(1);
    for other in [
        "https://evil.example.com",
        "https://login.example.com:8443",
        "http://localhost:3000",
    ] {
        let mut command = request(&a, &login, ItemKind::Login, active_login(&login));
        command.origin = Some(origin(other));
        TestCase::<RequestVaultItemUse>::new()
            .given_no_history()
            .when(command)
            .then_error(RequestVaultItemUseError::OriginMismatch { origin: origin(other) });
    }
}

#[test]
fn a_use_that_fills_no_page_refuses_an_origin() {
    let a = attempt(1);
    let env = item(2);
    let mut command = request(
        &a,
        &env,
        ItemKind::EnvironmentSecret,
        active_env(&env, "OPENAI_API_KEY"),
    );
    command.origin = Some(origin("https://shop.example.com"));
    TestCase::<RequestVaultItemUse>::new()
        .given_no_history()
        .when(command)
        .then_error(RequestVaultItemUseError::OriginNotApplicable {
            use_kind: "environment_bind",
        });
}

#[test]
fn a_contact_fill_that_asks_to_submit_records_it_on_the_event() {
    let a = attempt(1);
    let contact = item(4);
    let mut command = request(&a, &contact, ItemKind::Contact, active_contact(&contact));
    command.origin = Some(origin("https://shop.example.com"));
    command.submit = true;
    TestCase::<RequestVaultItemUse>::new()
        .given_no_history()
        .when(command)
        .then([started_submitting(&a, &contact, "https://shop.example.com")]);
}

#[test]
fn a_contact_fill_does_not_submit_unless_the_request_says_so() {
    let a = attempt(1);
    let contact = item(4);
    let mut command = request(&a, &contact, ItemKind::Contact, active_contact(&contact));
    command.origin = Some(origin("https://shop.example.com"));
    TestCase::<RequestVaultItemUse>::new()
        .given_no_history()
        .when(command)
        .then([started_on(
            &a,
            &contact,
            UseKind::ContactFill,
            "https://shop.example.com",
        )]);
}

#[test]
fn a_use_that_fills_no_contact_form_refuses_to_submit() {
    let a = attempt(1);
    let login = item(1);
    let mut command = request(&a, &login, ItemKind::Login, active_login(&login));
    command.submit = true;
    TestCase::<RequestVaultItemUse>::new()
        .given_no_history()
        .when(command)
        .then_error(RequestVaultItemUseError::SubmitNotApplicable {
            use_kind: "login_sign_in",
        });
    let env = item(2);
    let mut command = request(
        &a,
        &env,
        ItemKind::EnvironmentSecret,
        active_env(&env, "OPENAI_API_KEY"),
    );
    command.submit = true;
    TestCase::<RequestVaultItemUse>::new()
        .given_no_history()
        .when(command)
        .then_error(RequestVaultItemUseError::SubmitNotApplicable {
            use_kind: "environment_bind",
        });
}

#[test]
fn the_submit_flag_folds_into_the_attempt_state() {
    let a = attempt(1);
    let contact = item(4);
    let state: AttemptState = fold([started_submitting(&a, &contact, "https://shop.example.com")]);
    assert!(state.submit());
    let plain: AttemptState = fold([started(&a, &contact, UseKind::ContactFill)]);
    assert!(!plain.submit(), "an attempt started without the flag does not submit");
}

#[test]
fn the_origin_folds_into_the_attempt_state() {
    let a = attempt(1);
    let contact = item(4);
    let state: AttemptState = fold([started_on(
        &a,
        &contact,
        UseKind::ContactFill,
        "https://shop.example.com",
    )]);
    assert_eq!(state.origin(), Some(origin("https://shop.example.com")));
    let none: AttemptState = fold([started(&a, &contact, UseKind::ContactFill)]);
    assert_eq!(
        none.origin(),
        None,
        "an attempt started before the field existed has no origin"
    );
}

#[test]
fn a_started_event_whose_amount_disagrees_with_its_kind_does_not_fold() {
    let a = attempt(1);
    let login = item(1);
    let mut event = started(&a, &login, UseKind::LoginSignIn);
    if let Some(trogonai_agent_vault_proto::VaultUseAttemptEventCase::VaultUseAttemptStarted(e)) = event.event.as_mut()
    {
        e.charge = Some(usd(100).to_proto()).into();
    }
    assert_eq!(
        AttemptState::default().evolve(&event).unwrap_err(),
        EvolveError::ChargeMismatch
    );
}

#[test]
fn reject_a_second_start_of_the_same_attempt() {
    let a = attempt(1);
    let login = item(1);
    TestCase::<RequestVaultItemUse>::new()
        .given([started(&a, &login, UseKind::LoginSignIn)])
        .when(request(&a, &login, ItemKind::Login, active_login(&login)))
        .then_error(RequestVaultItemUseError::AlreadyStarted { attempt_id: a.clone() });
}

#[test]
fn reject_use_without_a_grant() {
    let id = item(1);
    let vault = vault_with([opened(), admitted(&id, ItemKind::Login, None)]);
    let no_grant = grant_with([]);
    let item_state = item_with(active_login(&id));
    assert_eq!(
        UseEvidence::from_streams(&vault, &no_grant, &item_state, &agent(), UseKind::LoginSignIn).unwrap_err(),
        EvidenceError::GrantNotLive
    );
    let revoked_grant = grant_with([granted(&id, UseKind::LoginSignIn), revoked(&id, UseKind::LoginSignIn)]);
    assert_eq!(
        UseEvidence::from_streams(&vault, &revoked_grant, &item_state, &agent(), UseKind::LoginSignIn).unwrap_err(),
        EvidenceError::GrantNotLive
    );
}

#[test]
fn reject_use_by_another_agent_or_for_another_use() {
    let id = item(1);
    let vault = vault_with([opened(), admitted(&id, ItemKind::Login, None)]);
    let live = grant_with([granted(&id, UseKind::LoginSignIn)]);
    let item_state = item_with(active_login(&id));
    let other_agent = crate::domain::AgentId::parse("agent_other").unwrap();
    assert_eq!(
        UseEvidence::from_streams(&vault, &live, &item_state, &other_agent, UseKind::LoginSignIn).unwrap_err(),
        EvidenceError::GrantMismatch
    );
    assert_eq!(
        UseEvidence::from_streams(&vault, &live, &item_state, &agent(), UseKind::CardCharge).unwrap_err(),
        EvidenceError::GrantMismatch
    );
}

#[test]
fn reject_use_of_a_disabled_item_or_in_a_closed_vault() {
    let id = item(1);
    let vault = vault_with([opened(), admitted(&id, ItemKind::Login, None)]);
    let live = grant_with([granted(&id, UseKind::LoginSignIn)]);
    let disabled_item = item_with(active_login(&id).into_iter().chain([disabled(&id)]));
    assert_eq!(
        UseEvidence::from_streams(&vault, &live, &disabled_item, &agent(), UseKind::LoginSignIn).unwrap_err(),
        EvidenceError::ItemNotActive { item_id: id.clone() }
    );
    let closed_vault = vault_with([opened(), admitted(&id, ItemKind::Login, None), released(&id), closed()]);
    assert_eq!(
        UseEvidence::from_streams(
            &closed_vault,
            &live,
            &item_with(active_login(&id)),
            &agent(),
            UseKind::LoginSignIn
        )
        .unwrap_err(),
        EvidenceError::VaultNotOpen
    );
}

#[test]
fn evidence_exposes_what_it_proved() {
    let id = item(1);
    let evidence = use_evidence(&id, ItemKind::Login, active_login(&id));
    assert_eq!(evidence.item_id(), &id);
    assert_eq!(evidence.agent_id(), &agent());
    assert_eq!(evidence.use_kind(), UseKind::LoginSignIn);
    assert_eq!(evidence.project_id(), &project());
    assert_eq!(evidence.grant_id(), &grant(&id, UseKind::LoginSignIn));
}

#[test]
fn sign_in_succeeds_or_fails() {
    let a = attempt(1);
    let id = item(1);
    TestCase::<CompleteLoginSignIn>::new()
        .given([started(&a, &id, UseKind::LoginSignIn)])
        .when(CompleteLoginSignIn {
            attempt_id: a.clone(),
            outcome: UseOutcome::Succeeded(website()),
        })
        .then([signed_in(&a, &id)]);
    TestCase::<CompleteLoginSignIn>::new()
        .given([started(&a, &id, UseKind::LoginSignIn)])
        .when(CompleteLoginSignIn {
            attempt_id: a.clone(),
            outcome: UseOutcome::Failed(UseFailureReason::CredentialsRejected),
        })
        .then([sign_in_failed(&a, &id, UseFailureReason::CredentialsRejected)]);
}

#[test]
fn environment_secret_binds_or_fails() {
    let a = attempt(2);
    let id = item(2);
    TestCase::<CompleteEnvironmentSecretBind>::new()
        .given([started(&a, &id, UseKind::EnvironmentBind)])
        .when(CompleteEnvironmentSecretBind {
            attempt_id: a.clone(),
            outcome: UseOutcome::Succeeded(EnvironmentBinding {
                variable_name: VariableName::parse("OPENAI_API_KEY").unwrap(),
                lease_id: LeaseId::parse("lease-1").unwrap(),
            }),
        })
        .then([bound(&a, &id)]);
    TestCase::<CompleteEnvironmentSecretBind>::new()
        .given([started(&a, &id, UseKind::EnvironmentBind)])
        .when(CompleteEnvironmentSecretBind {
            attempt_id: a.clone(),
            outcome: UseOutcome::Failed(UseFailureReason::LeaseUnavailable),
        })
        .then([bind_failed(&a, &id, UseFailureReason::LeaseUnavailable)]);
}

#[test]
fn contact_is_filled_or_fails() {
    let a = attempt(3);
    let id = item(4);
    TestCase::<CompleteContactFill>::new()
        .given([started(&a, &id, UseKind::ContactFill)])
        .when(CompleteContactFill {
            attempt_id: a.clone(),
            outcome: UseOutcome::Succeeded(()),
        })
        .then([filled(&a, &id)]);
    TestCase::<CompleteContactFill>::new()
        .given([started(&a, &id, UseKind::ContactFill)])
        .when(CompleteContactFill {
            attempt_id: a.clone(),
            outcome: UseOutcome::Failed(UseFailureReason::FillIncomplete),
        })
        .then([fill_failed(&a, &id, UseFailureReason::FillIncomplete)]);
}

#[test]
fn card_is_charged_or_declined() {
    let a = attempt(4);
    let id = item(3);
    TestCase::<CompletePaymentCardCharge>::new()
        .given([started(&a, &id, UseKind::CardCharge)])
        .when(CompletePaymentCardCharge {
            attempt_id: a.clone(),
            outcome: UseOutcome::Succeeded(CardCharge {
                charge_ref: ProcessorChargeRef::parse("charge-1").unwrap(),
                amount: usd(2500),
            }),
        })
        .then([charged(&a, &id)]);
    TestCase::<CompletePaymentCardCharge>::new()
        .given([started(&a, &id, UseKind::CardCharge)])
        .when(CompletePaymentCardCharge {
            attempt_id: a.clone(),
            outcome: UseOutcome::Failed(UseFailureReason::CardDeclined),
        })
        .then([charge_failed(&a, &id, UseFailureReason::CardDeclined)]);
}

#[test]
fn a_processor_may_report_that_the_world_moved_on() {
    let a = attempt(1);
    let id = item(1);
    for reason in [UseFailureReason::ItemUnavailable, UseFailureReason::GrantRevoked] {
        TestCase::<CompleteLoginSignIn>::new()
            .given([started(&a, &id, UseKind::LoginSignIn)])
            .when(CompleteLoginSignIn {
                attempt_id: a.clone(),
                outcome: UseOutcome::Failed(reason),
            })
            .then([sign_in_failed(&a, &id, reason)]);
    }
}

#[test]
fn reject_a_reason_that_does_not_fit_the_use() {
    let a = attempt(1);
    let id = item(1);
    TestCase::<CompleteLoginSignIn>::new()
        .given([started(&a, &id, UseKind::LoginSignIn)])
        .when(CompleteLoginSignIn {
            attempt_id: a.clone(),
            outcome: UseOutcome::Failed(UseFailureReason::CardDeclined),
        })
        .then_error(CompleteUseError::ReasonNotApplicable {
            reason: "card_declined",
            use_kind: "login_sign_in",
        });
}

#[test]
fn reject_a_second_outcome() {
    let a = attempt(1);
    let id = item(1);
    TestCase::<CompleteLoginSignIn>::new()
        .given([started(&a, &id, UseKind::LoginSignIn), signed_in(&a, &id)])
        .when(CompleteLoginSignIn {
            attempt_id: a.clone(),
            outcome: UseOutcome::Failed(UseFailureReason::SiteUnreachable),
        })
        .then_terminal(VaultUseAttemptOutcome::Succeeded);
    TestCase::<CompleteLoginSignIn>::new()
        .given([
            started(&a, &id, UseKind::LoginSignIn),
            sign_in_failed(&a, &id, UseFailureReason::SiteUnreachable),
        ])
        .when(CompleteLoginSignIn {
            attempt_id: a.clone(),
            outcome: UseOutcome::Succeeded(website()),
        })
        .then_terminal(VaultUseAttemptOutcome::Failed);
}

#[test]
fn reject_an_outcome_for_an_attempt_never_started() {
    let a = attempt(1);
    TestCase::<CompleteLoginSignIn>::new()
        .given_no_history()
        .when(CompleteLoginSignIn {
            attempt_id: a.clone(),
            outcome: UseOutcome::Succeeded(website()),
        })
        .then_error(CompleteUseError::NotFound { attempt_id: a.clone() });
}

#[test]
fn reject_an_outcome_of_the_wrong_kind() {
    let a = attempt(1);
    let id = item(1);
    TestCase::<CompleteContactFill>::new()
        .given([started(&a, &id, UseKind::LoginSignIn)])
        .when(CompleteContactFill {
            attempt_id: a.clone(),
            outcome: UseOutcome::Succeeded(()),
        })
        .then_error(CompleteUseError::WrongUseKind {
            attempt_id: a.clone(),
            expected: "contact_fill",
            actual: "login_sign_in",
        });
}

#[test]
fn attempt_state_tracks_status() {
    let a = attempt(1);
    let id = item(1);
    let started_state: AttemptState = fold([started(&a, &id, UseKind::LoginSignIn)]);
    assert_eq!(started_state.status(), Some(AttemptStatus::Started));
    assert!(trogon_decider_testing::terminal_outcome(&started_state).is_none());
    assert_eq!(started_state.attempt_id(), Some(a.clone()));
    assert_eq!(started_state.item_id(), Some(id.clone()));
    assert_eq!(started_state.agent_id(), Some(agent()));
    assert_eq!(started_state.session_id(), Some(session()));
    assert_eq!(started_state.project_id(), Some(project()));
    assert_eq!(started_state.grant_id(), Some(grant(&id, UseKind::LoginSignIn)));
    let done: AttemptState = fold([started(&a, &id, UseKind::LoginSignIn), signed_in(&a, &id)]);
    assert_eq!(done.status(), Some(AttemptStatus::Succeeded));
    assert_eq!(
        trogon_decider_testing::terminal_outcome(&done),
        Some(VaultUseAttemptOutcome::Succeeded)
    );
    let failed: AttemptState = fold([
        started(&a, &id, UseKind::LoginSignIn),
        sign_in_failed(&a, &id, UseFailureReason::SiteUnreachable),
    ]);
    assert_eq!(failed.status(), Some(AttemptStatus::Failed));
    assert_eq!(
        trogon_decider_testing::terminal_outcome(&failed),
        Some(VaultUseAttemptOutcome::Failed)
    );
    assert!(event_attempt_id(&signed_in(&a, &id)).is_some());
    assert!(event_attempt_id(&v1alpha1::VaultUseAttemptEvent::default()).is_none());
}

#[test]
fn an_attempt_keeps_the_grant_id_recorded_at_start() {
    let recorded = crate::domain::GrantId::parse("grt_70c0acd6-8c74-52f7-865b-da0cb9a70027").unwrap();
    let mut event = started(&attempt(1), &item(1), UseKind::LoginSignIn);
    let Some(trogonai_agent_vault_proto::VaultUseAttemptEventCase::VaultUseAttemptStarted(started)) = &mut event.event
    else {
        panic!("expected VaultUseAttemptStarted");
    };
    started.grant_id = recorded.to_proto().into();
    let state = AttemptState::default().evolve(&event).unwrap();
    assert_eq!(state.grant_id(), Some(recorded));
    assert_eq!(AttemptState::try_from(state.as_ref().clone()), Ok(state));
}

#[test]
fn evolve_rejects_impossible_attempt_histories() {
    let a = attempt(1);
    let b = attempt(2);
    let id = item(1);
    let replay = |events: Vec<v1alpha1::VaultUseAttemptEvent>| {
        events
            .into_iter()
            .try_fold(AttemptState::default(), |state, event| state.evolve(&event))
    };
    let start = || started(&a, &id, UseKind::LoginSignIn);
    assert_eq!(
        replay(vec![v1alpha1::VaultUseAttemptEvent::default()]).unwrap_err(),
        EvolveError::MissingEvent
    );
    assert_eq!(replay(vec![start(), start()]).unwrap_err(), EvolveError::AlreadyStarted);
    assert_eq!(replay(vec![signed_in(&a, &id)]).unwrap_err(), EvolveError::NotStarted);
    assert_eq!(
        replay(vec![start(), signed_in(&a, &id), signed_in(&a, &id)]).unwrap_err(),
        EvolveError::AlreadyCompleted
    );
    assert_eq!(
        replay(vec![start(), signed_in(&b, &id)]).unwrap_err(),
        EvolveError::ForeignAttempt
    );
    assert_eq!(
        replay(vec![start(), filled(&a, &id)]).unwrap_err(),
        EvolveError::WrongUseKind
    );
    let missing = v1alpha1::VaultUseAttemptEvent {
        event: Some(v1alpha1::VaultUseAttemptStarted::default().into()),
    };
    assert_eq!(
        replay(vec![missing]).unwrap_err(),
        EvolveError::MissingField("attempt_id")
    );
}

#[test]
fn attempt_reason_codes_are_stable() {
    let a = attempt(1);
    assert_eq!(
        RequestVaultItemUseError::AlreadyStarted { attempt_id: a.clone() }.reason_code(),
        "ATTEMPT_ALREADY_STARTED"
    );
    assert_eq!(
        RequestVaultItemUseError::ChargeRequired.reason_code(),
        "CHARGE_REQUIRED"
    );
    assert_eq!(
        RequestVaultItemUseError::ChargeNotApplicable { use_kind: "x" }.reason_code(),
        "CHARGE_NOT_APPLICABLE"
    );
    assert_eq!(
        RequestVaultItemUseError::OriginRequired.reason_code(),
        "ORIGIN_REQUIRED"
    );
    assert_eq!(
        RequestVaultItemUseError::OriginNotApplicable { use_kind: "x" }.reason_code(),
        "ORIGIN_NOT_APPLICABLE"
    );
    assert_eq!(
        RequestVaultItemUseError::OriginMismatch {
            origin: origin("https://a.example.com")
        }
        .reason_code(),
        "ORIGIN_MISMATCH"
    );
    assert_eq!(
        CompleteUseError::NotFound { attempt_id: a.clone() }.reason_code(),
        "ATTEMPT_NOT_FOUND"
    );
    assert_eq!(
        CompleteUseError::WrongUseKind {
            attempt_id: a,
            expected: "x",
            actual: "y"
        }
        .reason_code(),
        "ATTEMPT_WRONG_USE_KIND"
    );
    assert_eq!(
        CompleteUseError::ReasonNotApplicable {
            reason: "x",
            use_kind: "y"
        }
        .reason_code(),
        "FAILURE_REASON_NOT_APPLICABLE"
    );
    assert_eq!(EvidenceError::GrantMismatch.reason_code(), "GRANT_MISMATCH");
}

#[test]
fn failure_reasons_apply_to_the_right_uses() {
    assert!(UseFailureReason::CredentialsRejected.applies_to(UseKind::LoginSignIn));
    assert!(!UseFailureReason::CredentialsRejected.applies_to(UseKind::CardCharge));
    assert!(UseFailureReason::LeaseUnavailable.applies_to(UseKind::EnvironmentBind));
    assert!(!UseFailureReason::LeaseUnavailable.applies_to(UseKind::ContactFill));
    assert!(UseFailureReason::ProcessorUnavailable.applies_to(UseKind::CardCharge));
    assert!(UseFailureReason::SecretUnavailable.applies_to(UseKind::EnvironmentBind));
    assert!(!UseFailureReason::SecretUnavailable.applies_to(UseKind::CardCharge));
}

// Claims.

fn claim(a: &AttemptId, dispatch: &str, claims_seen: u32) -> ClaimVaultUseAttempt {
    ClaimVaultUseAttempt {
        attempt_id: a.clone(),
        dispatch_id: DispatchId::parse(dispatch).unwrap(),
        claims_seen,
    }
}

#[test]
fn a_processor_claims_a_started_attempt() {
    let a = attempt(1);
    let id = item(1);
    TestCase::<ClaimVaultUseAttempt>::new()
        .given([started(&a, &id, UseKind::LoginSignIn)])
        .when(claim(&a, "worker-a", 0))
        .then([dispatched(&a, &id, "worker-a", 1)]);
}

#[test]
fn a_second_claim_that_did_not_see_the_first_is_refused() {
    let a = attempt(1);
    let id = item(1);
    TestCase::<ClaimVaultUseAttempt>::new()
        .given([
            started(&a, &id, UseKind::LoginSignIn),
            dispatched(&a, &id, "worker-a", 1),
        ])
        .when(claim(&a, "worker-b", 0))
        .then_error(ClaimVaultUseAttemptError::ClaimMoved {
            attempt_id: a.clone(),
            expected: 0,
            actual: 1,
        });
}

#[test]
fn a_processor_takes_over_a_claim_it_saw_go_quiet() {
    let a = attempt(1);
    let id = item(1);
    TestCase::<ClaimVaultUseAttempt>::new()
        .given([
            started(&a, &id, UseKind::LoginSignIn),
            dispatched(&a, &id, "worker-a", 1),
        ])
        .when(claim(&a, "worker-b", 1))
        .then([dispatched(&a, &id, "worker-b", 2)]);
}

#[test]
fn a_takeover_of_a_claim_that_already_moved_is_refused() {
    let a = attempt(1);
    let id = item(1);
    TestCase::<ClaimVaultUseAttempt>::new()
        .given([
            started(&a, &id, UseKind::LoginSignIn),
            dispatched(&a, &id, "worker-a", 1),
            dispatched(&a, &id, "worker-b", 2),
        ])
        .when(claim(&a, "worker-c", 1))
        .then_error(ClaimVaultUseAttemptError::ClaimMoved {
            attempt_id: a.clone(),
            expected: 1,
            actual: 2,
        });
}

#[test]
fn reject_claiming_an_attempt_that_has_an_outcome_or_no_stream() {
    let a = attempt(1);
    let id = item(1);
    TestCase::<ClaimVaultUseAttempt>::new()
        .given([started(&a, &id, UseKind::LoginSignIn), signed_in(&a, &id)])
        .when(claim(&a, "worker-a", 0))
        .then_terminal(VaultUseAttemptOutcome::Succeeded);
    TestCase::<ClaimVaultUseAttempt>::new()
        .given_no_history()
        .when(claim(&a, "worker-a", 0))
        .then_error(ClaimVaultUseAttemptError::NotFound { attempt_id: a.clone() });
}

#[test]
fn a_claimed_attempt_still_completes_once() {
    let a = attempt(1);
    let id = item(1);
    let state: AttemptState = fold([
        started(&a, &id, UseKind::LoginSignIn),
        dispatched(&a, &id, "worker-a", 1),
    ]);
    assert_eq!(state.claim_number(), 1);
    assert_eq!(state.dispatch_id().unwrap().as_str(), "worker-a");
    TestCase::<CompleteLoginSignIn>::new()
        .given([
            started(&a, &id, UseKind::LoginSignIn),
            dispatched(&a, &id, "worker-a", 1),
        ])
        .when(CompleteLoginSignIn {
            attempt_id: a.clone(),
            outcome: UseOutcome::Succeeded(website()),
        })
        .then([signed_in(&a, &id)]);
}

#[test]
fn evolve_refuses_a_claim_out_of_order_or_after_an_outcome() {
    let a = attempt(1);
    let id = item(1);
    let started_state: AttemptState = fold([started(&a, &id, UseKind::LoginSignIn)]);
    assert_eq!(
        started_state
            .clone()
            .evolve(&dispatched(&a, &id, "worker-a", 2))
            .unwrap_err(),
        EvolveError::ClaimOutOfOrder { current: 0, got: 2 }
    );
    assert_eq!(
        AttemptState::default()
            .evolve(&dispatched(&a, &id, "worker-a", 1))
            .unwrap_err(),
        EvolveError::NotStarted
    );
    let done: AttemptState = fold([started(&a, &id, UseKind::LoginSignIn), signed_in(&a, &id)]);
    assert_eq!(
        done.evolve(&dispatched(&a, &id, "worker-a", 1)).unwrap_err(),
        EvolveError::AlreadyCompleted
    );
}

#[test]
fn restoration_rejects_missing_status_instead_of_readmitting_a_completed_attempt() {
    let a = attempt(1);
    let id = item(1);
    let completed: AttemptState = fold([started(&a, &id, UseKind::LoginSignIn), signed_in(&a, &id)]);
    let mut snapshot = completed.as_ref().clone();
    assert_eq!(AttemptState::try_from(snapshot.clone()), Ok(completed));
    snapshot.status = None;
    assert_eq!(
        AttemptState::try_from(snapshot),
        Err(crate::StateInvariantError("status"))
    );
}

#[test]
fn replay_rejects_a_dispatch_for_another_item() {
    let a = attempt(1);
    let state: AttemptState = fold([started(&a, &item(1), UseKind::LoginSignIn)]);
    assert_eq!(
        state.evolve(&dispatched(&a, &item(2), "worker", 1)),
        Err(EvolveError::InvalidState(crate::StateInvariantError("item_id")))
    );
}

#[test]
fn exhausted_claims_cannot_wrap_to_zero() {
    let a = attempt(1);
    let id = item(1);
    let state: AttemptState = fold([started(&a, &id, UseKind::LoginSignIn), dispatched(&a, &id, "worker", 1)]);
    let mut snapshot = state.as_ref().clone();
    snapshot.claim_number = Some(u32::MAX);
    let restored = AttemptState::try_from(snapshot).unwrap();
    assert_eq!(
        restored.clone().evolve(&dispatched(&a, &id, "worker", 0)),
        Err(EvolveError::ClaimOutOfOrder {
            current: u32::MAX,
            got: 0
        })
    );
    TestCase::<ClaimVaultUseAttempt>::new()
        .given_state(restored)
        .when(claim(&a, "worker", u32::MAX))
        .then_error(ClaimVaultUseAttemptError::ClaimsExhausted { attempt_id: a });
}
