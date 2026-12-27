use super::*;
use crate::domain::{ItemKind, UseFailureReason, UseKind};
use crate::item::{CardStage, ItemLifecycle};
use crate::test_support::*;

fn items(events: impl IntoIterator<Item = trogonai_proto::agent_vault::v1alpha1::VaultItemEvent>) -> VaultItemList {
    let mut list = VaultItemList::default();
    for event in events {
        list.apply(&event).unwrap();
    }
    list
}

fn three_active() -> VaultItemList {
    let mut events = active_login(&item(1));
    events.extend(active_contact(&item(4)));
    events.extend(active_env(&item(2), "OPENAI_API_KEY"));
    items(events)
}

#[test]
fn vault_list_after_three_active_items() {
    let list = three_active();
    let counts = list.counts();
    assert_eq!(
        counts,
        ItemCounts {
            all: 3,
            logins: 1,
            payment_cards: 0,
            contacts: 1,
            environment_secrets: 1
        }
    );
    let rows = list.rows();
    assert_eq!(rows.len(), 3);
    let login = rows.iter().find(|r| r.kind == ItemKind::Login).unwrap();
    assert_eq!(login.lifecycle, ItemLifecycle::Active);
    assert_eq!(login.profile_id.as_deref(), Some("profile_1"));
    assert_eq!(login.websites, vec!["login.example.com".to_string()]);
    let env = rows.iter().find(|r| r.kind == ItemKind::EnvironmentSecret).unwrap();
    assert_eq!(env.variable_name.as_deref(), Some("OPENAI_API_KEY"));
    assert_eq!(env.secret_version, Some(1));
    // No secret value or reference is part of a row.
    let dump = format!("{rows:?}");
    assert!(!dump.contains("secret-ref"));
}

#[test]
fn reserved_destroyed_and_aborted_items_are_not_listed() {
    let mut events = vec![login_reserved(&item(1))];
    events.extend(active_login(&item(5)));
    events.extend([disabled(&item(5)), destruction_scheduled(&item(5)), destroyed(&item(5))]);
    events.extend([
        card_reserved(&item(3)),
        write_aborted(&item(3), crate::domain::WriteAbortReason::CardRejected),
    ]);
    let list = items(events);
    assert_eq!(list.counts().all, 0);
}

#[test]
fn a_disabled_item_stays_listed() {
    let id = item(1);
    let mut events = active_login(&id);
    events.push(disabled(&id));
    let list = items(events);
    assert_eq!(list.counts().all, 1);
    assert_eq!(list.rows()[0].lifecycle, ItemLifecycle::Disabled);
}

#[test]
fn a_card_row_shows_only_what_is_safe() {
    let id = item(3);
    let list = items(active_card(&id));
    let row = &list.rows()[0];
    assert_eq!(row.kind, ItemKind::PaymentCard);
    assert_eq!(row.card_stage, Some(CardStage::Verified));
    assert_eq!(row.last_four.as_deref(), Some("4242"));
    assert_eq!(row.expiry, Some((12, 2030)));
    assert!(!format!("{row:?}").contains("token-ref"));
}

#[test]
fn item_detail_follows_one_item() {
    let id = item(1);
    let mut detail = VaultItemDetail::default();
    assert!(detail.row().is_none());
    for event in active_login(&id) {
        detail.apply(&event).unwrap();
    }
    assert_eq!(detail.row().unwrap().lifecycle, ItemLifecycle::Active);
    detail.apply(&secret_replaced(&id, 2)).unwrap();
    assert_eq!(detail.row().unwrap().secret_version, Some(2));
}

#[test]
fn an_impossible_item_event_is_reported() {
    let mut list = VaultItemList::default();
    assert!(matches!(list.apply(&activated(&item(1))), Err(ReadModelError::Item(_))));
    assert_eq!(
        list.apply(&trogonai_proto::agent_vault::v1alpha1::VaultItemEvent::default())
            .unwrap_err(),
        ReadModelError::MissingId
    );
}

#[test]
fn summary_counts_one_vault() {
    let mut summary = AgentVaultSummary::default();
    assert!(!summary.is_open());
    for event in [opened(), admitted(&item(1), ItemKind::Login, None)] {
        summary.apply_vault(&event).unwrap();
    }
    for event in active_login(&item(1)) {
        summary.apply_item(&event).unwrap();
    }
    assert!(summary.is_open());
    assert_eq!(summary.counts().logins, 1);
    assert_eq!(summary.counts().all, 1);
}

#[test]
fn grant_list_tracks_live_grants() {
    let id = item(1);
    let mut list = VaultUseGrantList::default();
    list.apply(&granted(&id, UseKind::LoginSignIn)).unwrap();
    assert_eq!(list.live().len(), 1);
    assert_eq!(list.for_item(id.as_str()).len(), 1);
    list.apply(&revoked(&id, UseKind::LoginSignIn)).unwrap();
    assert!(list.live().is_empty());
    let rows = list.rows();
    assert_eq!(rows.len(), 1);
    assert!(!rows[0].live);
    assert_eq!(rows[0].use_kind, UseKind::LoginSignIn);
    assert_eq!(rows[0].agent_id, "agent_9");
    assert!(list.for_item(item(2).as_str()).is_empty());
}

#[test]
fn attempt_view_after_a_failed_sign_in() {
    let (a, id) = (attempt(1), item(1));
    let mut view = VaultUseAttemptView::default();
    assert!(view.outcome().is_none());
    view.apply(&started(&a, &id, UseKind::LoginSignIn)).unwrap();
    assert_eq!(view.outcome(), Some(AttemptOutcome::Pending));
    view.apply(&sign_in_failed(&a, &id, UseFailureReason::CredentialsRejected))
        .unwrap();
    assert_eq!(
        view.outcome(),
        Some(AttemptOutcome::Failed(UseFailureReason::CredentialsRejected))
    );
    assert_eq!(view.use_kind(), Some(UseKind::LoginSignIn));
    assert_eq!(view.attempt_id().as_deref(), Some(a.as_str()));
}

#[test]
fn attempt_view_after_a_successful_sign_in() {
    let (a, id) = (attempt(1), item(1));
    let mut view = VaultUseAttemptView::default();
    view.apply(&started(&a, &id, UseKind::LoginSignIn)).unwrap();
    view.apply(&signed_in(&a, &id)).unwrap();
    assert_eq!(
        view.outcome(),
        Some(AttemptOutcome::Succeeded(UseDetail::LoginSignedIn {
            website: "login.example.com".to_string()
        }))
    );
    assert!(matches!(
        view.apply(&signed_in(&a, &id)),
        Err(ReadModelError::Attempt(_))
    ));
}

#[test]
fn live_environment_secret_names_follow_admission_and_release() {
    let mut names = LiveEnvironmentSecretNames::default();
    for event in [
        opened(),
        admitted(&item(2), ItemKind::EnvironmentSecret, Some("OPENAI_API_KEY")),
        admitted(&item(6), ItemKind::EnvironmentSecret, Some("ANTHROPIC_API_KEY")),
        admitted(&item(1), ItemKind::Login, None),
    ] {
        names.apply(&event).unwrap();
    }
    assert_eq!(names.names(), vec!["ANTHROPIC_API_KEY", "OPENAI_API_KEY"]);
    assert!(names.contains("OPENAI_API_KEY"));
    names.apply(&released(&item(2))).unwrap();
    assert!(!names.contains("OPENAI_API_KEY"));
    names.apply(&closed()).unwrap();
}

#[test]
fn the_todo_lists_the_next_step_of_each_item_and_open_attempts() {
    let mut todo = VaultUseTodo::default();
    for event in [
        login_reserved(&item(1)),
        env_reserved(&item(2), "A_KEY"),
        secret_stored(&item(2)),
        card_reserved(&item(3)),
    ] {
        todo.apply_item(&event).unwrap();
    }
    let work: std::collections::BTreeMap<_, _> = todo.item_work().into_iter().collect();
    assert_eq!(work[item(1).to_string().as_str()], ItemWork::StoreSecret);
    assert_eq!(work[item(2).to_string().as_str()], ItemWork::Activate);
    assert_eq!(work[item(3).to_string().as_str()], ItemWork::Tokenize);
    todo.apply_item(&tokenized(&item(3))).unwrap();
    assert_eq!(
        todo.item_work()
            .into_iter()
            .find(|(id, _)| id == &item(3).to_string())
            .unwrap()
            .1,
        ItemWork::VerifyCard
    );
    todo.apply_item(&verified(&item(3))).unwrap();
    assert_eq!(
        todo.item_work()
            .into_iter()
            .find(|(id, _)| id == &item(3).to_string())
            .unwrap()
            .1,
        ItemWork::Activate
    );
    for event in active_login(&item(1)).iter().skip(1) {
        todo.apply_item(event).unwrap();
    }
    assert!(!todo.item_work().iter().any(|(id, _)| id == &item(1).to_string()));

    todo.apply_item(&disabled(&item(1))).unwrap();
    todo.apply_item(&destruction_scheduled(&item(1))).unwrap();
    assert!(
        todo.item_work()
            .contains(&(item(1).to_string(), ItemWork::CompleteDestruction))
    );

    let (a, b) = (attempt(1), attempt(2));
    todo.apply_attempt(&started(&a, &item(1), UseKind::LoginSignIn))
        .unwrap();
    todo.apply_attempt(&started(&b, &item(2), UseKind::EnvironmentBind))
        .unwrap();
    assert_eq!(todo.attempt_work().len(), 2);
    todo.apply_attempt(&signed_in(&a, &item(1))).unwrap();
    assert_eq!(
        todo.attempt_work(),
        vec![(b.to_string(), item(2).to_string(), UseKind::EnvironmentBind)]
    );
}
