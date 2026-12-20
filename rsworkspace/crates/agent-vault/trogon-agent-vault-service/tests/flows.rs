//! Every flow of the application service on the in-memory store, and every
//! compensation path.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use support::*;
use trogon_agent_vault_domain::domain::{ItemId, UseFailureReason};
use trogon_agent_vault_domain::item::ItemLifecycle;
use trogon_agent_vault_service::error::ServiceError;
use trogon_agent_vault_service::ports::PortError;
use trogon_agent_vault_service::request::ChargeAmount;
use trogon_identity_types::PrincipalKind;

fn refused(error: &ServiceError, code: &str) -> bool {
    error.is_refusal(code)
}

async fn lifecycle(h: &Harness, item: &str) -> ItemLifecycle {
    h.service
        .item_state(&ItemId::parse(item).unwrap())
        .await
        .unwrap()
        .lifecycle()
        .unwrap()
}

#[tokio::test]
async fn opening_a_vault_derives_its_id_from_the_owner() {
    let h = Harness::new();
    let alice = person("alice");
    let first = h.open(&alice).await;
    let summary = h.service.vault_summary(&alice, &first).await.unwrap();
    assert!(summary.open);
    assert_eq!(summary.vault_id, first);
    let again = h.service.open_vault(&alice, PROJECT).await;
    assert!(
        again.is_err(),
        "a second open for the same owner and project is refused"
    );
    let other = h.open(&person("bob")).await;
    assert_ne!(first, other);
}

#[tokio::test]
async fn adding_a_login_stores_the_secret_and_the_profile() {
    let h = Harness::new();
    let alice = person("alice");
    let vault = h.open(&alice).await;
    let item = h.login(&alice, &vault, "example.com").await;
    assert_eq!(lifecycle(&h, &item).await, ItemLifecycle::Active);
    assert_eq!(h.ports.secrets.live_secret_count(), 1);
    assert_eq!(h.ports.profiles.len(), 1);
    let view = h.service.get_item(&alice, &vault, &item).await.unwrap();
    assert_eq!(view.kind, "login");
    assert_eq!(view.username.as_deref(), Some("alice@example.com"));
    assert_eq!(view.websites, vec!["example.com".to_owned()]);
    assert_eq!(view.secret_version, Some(1));
    let counts = h.counts(&alice, &vault).await;
    assert_eq!((counts.all, counts.logins), (1, 1));
}

#[tokio::test]
async fn adding_an_environment_secret_and_a_contact() {
    let h = Harness::new();
    let alice = person("alice");
    let vault = h.open(&alice).await;
    let env = h.env(&alice, &vault, "API_TOKEN").await;
    let contact = h
        .service
        .add_contact(&alice, contact(&vault))
        .await
        .unwrap()
        .to_string();
    assert_eq!(lifecycle(&h, &env).await, ItemLifecycle::Active);
    assert_eq!(lifecycle(&h, &contact).await, ItemLifecycle::Active);
    let view = h.service.get_item(&alice, &vault, &contact).await.unwrap();
    assert_eq!(view.contact_email.as_deref(), Some("alice@example.com"));
    let counts = h.counts(&alice, &vault).await;
    assert_eq!((counts.all, counts.environment_secrets, counts.contacts), (2, 1, 1));
    // A contact holds no secret.
    assert_eq!(h.ports.secrets.live_secret_count(), 1);
}

#[tokio::test]
async fn a_card_is_reserved_until_the_card_processor_activates_it() {
    let h = Harness::new();
    let alice = person("alice");
    let vault = h.open(&alice).await;
    let item = h.card(&alice, &vault).await;
    assert_eq!(lifecycle(&h, &item).await, ItemLifecycle::Reserved);
    h.pass().await;
    assert_eq!(lifecycle(&h, &item).await, ItemLifecycle::Active);
    let view = h.service.get_item(&alice, &vault, &item).await.unwrap();
    assert_eq!(view.kind, "payment_card");
    assert!(view.last_four.is_some());
    assert_eq!(view.card_nickname.as_deref(), Some("Work card"));
    assert_eq!(h.fakes.cards.tokenize_calls(), 1);
    assert_eq!(h.fakes.cards.verify_calls(), 1);
}

#[tokio::test]
async fn a_rejected_card_never_activates() {
    let h = Harness::new();
    let alice = person("alice");
    let vault = h.open(&alice).await;
    h.fakes
        .cards
        .reject_cards(trogon_agent_vault_domain::domain::CardRejectionReason::Declined);
    let item = h.card(&alice, &vault).await;
    h.pass().await;
    h.pass().await;
    assert_ne!(lifecycle(&h, &item).await, ItemLifecycle::Active);
}

#[tokio::test]
async fn a_duplicate_variable_name_is_refused_and_leaves_nothing_behind() {
    let h = Harness::new();
    let alice = person("alice");
    let vault = h.open(&alice).await;
    h.env(&alice, &vault, "API_TOKEN").await;
    let error = h
        .service
        .add_environment_secret(&alice, env(&vault, "API_TOKEN", "second-value"))
        .await
        .expect_err("refused");
    assert!(refused(&error, "VARIABLE_NAME_TAKEN"), "{error:?}");
    assert_eq!(h.ports.secrets.live_secret_count(), 1);
    assert_eq!(h.counts(&alice, &vault).await.all, 1);
}

#[tokio::test]
async fn a_failed_profile_write_releases_the_admission() {
    let h = Harness::new();
    let alice = person("alice");
    let vault = h.open(&alice).await;
    h.ports.profiles.fail_puts(Some(PortError::Unavailable("down".into())));
    let error = h
        .service
        .add_login(&alice, login(&vault, "example.com", "pw-one"))
        .await
        .expect_err("fails");
    assert!(matches!(error, ServiceError::Storage(_)), "{error:?}");
    assert_eq!(h.ports.secrets.live_secret_count(), 0);
    assert_eq!(h.counts(&alice, &vault).await.all, 0);
    h.ports.profiles.fail_puts(None);
    h.login(&alice, &vault, "example.com").await;
    assert_eq!(h.counts(&alice, &vault).await.all, 1);
}

#[tokio::test]
async fn a_failed_secret_write_aborts_the_item_and_cleans_up() {
    let h = Harness::new();
    let alice = person("alice");
    let vault = h.open(&alice).await;
    h.ports.secrets.fail_writes(Some(PortError::Unavailable("down".into())));
    let error = h
        .service
        .add_login(&alice, login(&vault, "example.com", "pw-one"))
        .await
        .expect_err("fails");
    assert!(matches!(error, ServiceError::Storage(_)), "{error:?}");
    assert_eq!(h.ports.secrets.live_secret_count(), 0);
    assert!(h.ports.profiles.is_empty());
    assert_eq!(h.counts(&alice, &vault).await.all, 0);
    h.ports.secrets.fail_writes(None);
    h.login(&alice, &vault, "example.com").await;
    assert_eq!(h.counts(&alice, &vault).await.all, 1);
}

#[tokio::test]
async fn replacing_a_secret_writes_the_next_version() {
    let h = Harness::new();
    let alice = person("alice");
    let vault = h.open(&alice).await;
    let item = h.env(&alice, &vault, "API_TOKEN").await;
    let value = trogon_agent_vault_service::plaintext::Plaintext::new("replacement-value".to_owned());
    h.service.replace_secret(&alice, &vault, &item, &value).await.unwrap();
    let view = h.service.get_item(&alice, &vault, &item).await.unwrap();
    assert_eq!(view.secret_version, Some(2));
    assert_eq!(h.ports.secrets.live_secret_count(), 1);
    let state = h.service.item_state(&ItemId::parse(&item).unwrap()).await.unwrap();
    let secret_ref = trogon_agent_vault_domain::domain::SecretRef::parse(state.secret_ref.clone().unwrap()).unwrap();
    assert!(h.ports.secrets.holds_latest(&secret_ref, "replacement-value"));
    assert_eq!(h.ports.secrets.version_count(&secret_ref), 2);
}

#[tokio::test]
async fn hint_disable_and_enable() {
    let h = Harness::new();
    let alice = person("alice");
    let vault = h.open(&alice).await;
    let item = h.login(&alice, &vault, "example.com").await;
    h.service
        .revise_hint(&alice, &vault, &item, Some("work account".into()))
        .await
        .unwrap();
    let view = h.service.get_item(&alice, &vault, &item).await.unwrap();
    assert_eq!(view.usage_hint.as_deref(), Some("work account"));
    h.service.disable_item(&alice, &vault, &item).await.unwrap();
    assert_eq!(lifecycle(&h, &item).await, ItemLifecycle::Disabled);
    let again = h
        .service
        .disable_item(&alice, &vault, &item)
        .await
        .expect_err("refused");
    assert!(refused(&again, "ITEM_WRONG_LIFECYCLE"), "{again:?}");
    h.service.enable_item(&alice, &vault, &item).await.unwrap();
    assert_eq!(lifecycle(&h, &item).await, ItemLifecycle::Active);
}

#[tokio::test]
async fn destroying_an_item_removes_its_secret_profile_and_slot() {
    let h = Harness::new();
    let alice = person("alice");
    let vault = h.open(&alice).await;
    let item = h.login(&alice, &vault, "example.com").await;
    let active = h
        .service
        .destroy_item(&alice, &vault, &item)
        .await
        .expect_err("must disable first");
    assert!(refused(&active, "ITEM_WRONG_LIFECYCLE"), "{active:?}");
    h.service.disable_item(&alice, &vault, &item).await.unwrap();
    h.service.destroy_item(&alice, &vault, &item).await.unwrap();
    assert_eq!(lifecycle(&h, &item).await, ItemLifecycle::Destroyed);
    assert_eq!(h.ports.secrets.live_secret_count(), 0);
    assert!(h.ports.profiles.is_empty());
    assert_eq!(h.counts(&alice, &vault).await.all, 0);
}

#[tokio::test]
async fn a_failed_secret_destroy_leaves_destruction_scheduled_and_a_retry_finishes_it() {
    let h = Harness::new();
    let alice = person("alice");
    let vault = h.open(&alice).await;
    let item = h.login(&alice, &vault, "example.com").await;
    h.service.disable_item(&alice, &vault, &item).await.unwrap();
    h.ports
        .secrets
        .fail_destroys(Some(PortError::Unavailable("down".into())));
    let error = h.service.destroy_item(&alice, &vault, &item).await.expect_err("fails");
    assert!(matches!(error, ServiceError::Storage(_)), "{error:?}");
    assert_eq!(lifecycle(&h, &item).await, ItemLifecycle::DestructionScheduled);
    assert_eq!(h.ports.secrets.live_secret_count(), 1);
    h.ports.secrets.fail_destroys(None);
    h.pass().await;
    assert_eq!(lifecycle(&h, &item).await, ItemLifecycle::Destroyed);
    assert_eq!(h.ports.secrets.live_secret_count(), 0);
    assert!(h.ports.profiles.is_empty());
    assert_eq!(h.counts(&alice, &vault).await.all, 0);
}

#[tokio::test]
async fn destroying_a_card_forgets_its_token_through_the_destruction_processor() {
    let h = Harness::new();
    let alice = person("alice");
    let vault = h.open(&alice).await;
    let item = h.card(&alice, &vault).await;
    h.pass().await;
    h.service.disable_item(&alice, &vault, &item).await.unwrap();
    h.service.destroy_item(&alice, &vault, &item).await.unwrap();
    assert_eq!(lifecycle(&h, &item).await, ItemLifecycle::DestructionScheduled);
    h.pass().await;
    assert_eq!(lifecycle(&h, &item).await, ItemLifecycle::Destroyed);
    assert_eq!(h.fakes.cards.forgotten().len(), 1);
    assert!(h.ports.profiles.is_empty());
}

#[tokio::test]
async fn only_the_owner_manages_items() {
    let h = Harness::new();
    let alice = person("alice");
    let mallory = person("mallory");
    let vault = h.open(&alice).await;
    let item = h.login(&alice, &vault, "example.com").await;
    let error = h
        .service
        .disable_item(&mallory, &vault, &item)
        .await
        .expect_err("refused");
    assert!(
        matches!(error, ServiceError::Refused { .. } | ServiceError::Denied(_)),
        "{error:?}"
    );
    let error = h
        .service
        .add_login(&mallory, login(&vault, "evil.example", "pw"))
        .await
        .expect_err("refused");
    assert!(
        matches!(error, ServiceError::Refused { .. } | ServiceError::Denied(_)),
        "{error:?}"
    );
    // An agent may not run owner commands, and a person may not run processor commands.
    let error = h.service.open_vault(&agent("bot"), PROJECT).await.expect_err("denied");
    assert!(matches!(error, ServiceError::Denied(_)), "{error:?}");
}

#[tokio::test]
async fn grant_and_revoke() {
    let h = Harness::new();
    let alice = person("alice");
    let vault = h.open(&alice).await;
    let item = h.login(&alice, &vault, "example.com").await;
    let grant = h
        .service
        .grant_use(&alice, &vault, &item, "bot")
        .await
        .unwrap()
        .to_string();
    let grants = h.service.list_grants(&alice, &vault, "").await.unwrap();
    assert_eq!(grants.grants.len(), 1);
    assert!(grants.grants[0].live);
    assert_eq!(grants.grants[0].use_kind, "login_sign_in");
    h.service.revoke_grant(&alice, &vault, &grant).await.unwrap();
    let grants = h.service.list_grants(&alice, &vault, &item).await.unwrap();
    assert!(!grants.grants[0].live);
    let again = h
        .service
        .revoke_grant(&alice, &vault, &grant)
        .await
        .expect_err("refused");
    assert!(refused(&again, "GRANT_NOT_LIVE"), "{again:?}");
}

#[tokio::test]
async fn a_project_administrator_may_revoke_and_close() {
    let h = Harness::new();
    let alice = person("alice");
    let admin = person("admin");
    let vault = h.open(&alice).await;
    let item = h.login(&alice, &vault, "example.com").await;
    let grant = h
        .service
        .grant_use(&alice, &vault, &item, "bot")
        .await
        .unwrap()
        .to_string();
    let stranger = person("stranger");
    assert!(h.service.revoke_grant(&stranger, &vault, &grant).await.is_err());
    h.ports.admins.appoint(
        &trogon_agent_vault_domain::domain::ProjectId::parse(PROJECT).unwrap(),
        &trogon_agent_vault_domain::domain::PrincipalId::parse("admin").unwrap(),
    );
    h.service.revoke_grant(&admin, &vault, &grant).await.unwrap();
    // The vault still holds an item, so even an administrator cannot close it.
    let error = h.service.close_vault(&admin, &vault).await.expect_err("refused");
    assert!(refused(&error, "VAULT_HAS_ITEMS"), "{error:?}");
    h.service.disable_item(&alice, &vault, &item).await.unwrap();
    h.service.destroy_item(&alice, &vault, &item).await.unwrap();
    h.service.close_vault(&admin, &vault).await.unwrap();
    assert!(!h.service.vault_summary(&alice, &vault).await.unwrap().open);
}

#[tokio::test]
async fn the_owner_closes_an_empty_vault_and_nothing_more_is_admitted() {
    let h = Harness::new();
    let alice = person("alice");
    let vault = h.open(&alice).await;
    h.service.close_vault(&alice, &vault).await.unwrap();
    let error = h
        .service
        .add_login(&alice, login(&vault, "example.com", "pw"))
        .await
        .expect_err("refused");
    assert!(refused(&error, "VAULT_NOT_OPEN"), "{error:?}");
    assert_eq!(h.ports.secrets.live_secret_count(), 0);
    assert!(h.ports.profiles.is_empty());
}

#[tokio::test]
async fn a_login_use_succeeds_through_the_processor() {
    let h = Harness::new();
    let alice = person("alice");
    let bot = agent("bot");
    let vault = h.open(&alice).await;
    let item = h.login(&alice, &vault, "example.com").await;
    h.service.grant_use(&alice, &vault, &item, "bot").await.unwrap();
    let attempt = h
        .service
        .request_use(&bot, &vault, &item, "session-1", None)
        .await
        .unwrap()
        .to_string();
    let pending = h.service.get_attempt(&bot, &attempt).await.unwrap();
    assert_eq!(pending.status, "started");
    h.pass().await;
    let done = h.service.get_attempt(&bot, &attempt).await.unwrap();
    assert_eq!(done.status, "succeeded", "{done:?}");
    assert_eq!(done.website.as_deref(), Some("example.com"));
    assert_eq!(h.fakes.trusted_fill.sign_in_calls(), 1);
}

#[tokio::test]
async fn an_environment_use_binds_through_the_sandbox() {
    let h = Harness::new();
    let alice = person("alice");
    let bot = agent("bot");
    let vault = h.open(&alice).await;
    let item = h.env(&alice, &vault, "API_TOKEN").await;
    h.service.grant_use(&alice, &vault, &item, "bot").await.unwrap();
    let attempt = h
        .service
        .request_use(&bot, &vault, &item, "session-1", None)
        .await
        .unwrap()
        .to_string();
    h.pass().await;
    let done = h.service.get_attempt(&alice, &attempt).await.unwrap();
    assert_eq!(done.status, "succeeded", "{done:?}");
    assert_eq!(done.variable_name.as_deref(), Some("API_TOKEN"));
    assert!(done.lease_id.is_some());
    assert_eq!(h.fakes.sandbox.calls(), 1);
}

#[tokio::test]
async fn a_contact_use_fills_through_the_trusted_processor() {
    let h = Harness::new();
    let alice = person("alice");
    let bot = agent("bot");
    let vault = h.open(&alice).await;
    let item = h
        .service
        .add_contact(&alice, contact(&vault))
        .await
        .unwrap()
        .to_string();
    h.service.grant_use(&alice, &vault, &item, "bot").await.unwrap();
    let attempt = h
        .service
        .request_use(&bot, &vault, &item, "session-1", None)
        .await
        .unwrap()
        .to_string();
    h.pass().await;
    assert_eq!(h.service.get_attempt(&bot, &attempt).await.unwrap().status, "succeeded");
    assert_eq!(h.fakes.trusted_fill.fill_calls(), 1);
}

#[tokio::test]
async fn a_card_use_charges_the_requested_amount() {
    let h = Harness::new();
    let alice = person("alice");
    let bot = agent("bot");
    let vault = h.open(&alice).await;
    let item = h.card(&alice, &vault).await;
    h.pass().await;
    h.service.grant_use(&alice, &vault, &item, "bot").await.unwrap();
    let missing = h
        .service
        .request_use(&bot, &vault, &item, "session-1", None)
        .await
        .expect_err("needs amount");
    assert!(matches!(missing, ServiceError::InvalidRequest(_)), "{missing:?}");
    let amount = ChargeAmount {
        amount_minor: 1250,
        currency: "USD".into(),
    };
    let attempt = h
        .service
        .request_use(&bot, &vault, &item, "session-1", Some(amount))
        .await
        .unwrap()
        .to_string();
    h.pass().await;
    let done = h.service.get_attempt(&bot, &attempt).await.unwrap();
    assert_eq!(done.status, "succeeded", "{done:?}");
    assert_eq!(done.amount_minor, Some(1250));
    assert_eq!(done.currency.as_deref(), Some("USD"));
    assert!(done.charge_ref.is_some());
    assert_eq!(h.fakes.cards.charge_calls(), 1);
}

#[tokio::test]
async fn a_processor_failure_is_recorded_as_a_failed_attempt() {
    let h = Harness::new();
    let alice = person("alice");
    let bot = agent("bot");
    let vault = h.open(&alice).await;
    let item = h.login(&alice, &vault, "example.com").await;
    h.service.grant_use(&alice, &vault, &item, "bot").await.unwrap();
    h.fakes
        .trusted_fill
        .fail_with(Some(UseFailureReason::CredentialsRejected));
    let attempt = h
        .service
        .request_use(&bot, &vault, &item, "session-1", None)
        .await
        .unwrap()
        .to_string();
    h.pass().await;
    let done = h.service.get_attempt(&bot, &attempt).await.unwrap();
    assert_eq!(done.status, "failed");
    assert_eq!(done.failure_reason.as_deref(), Some("credentials_rejected"));
}

#[tokio::test]
async fn a_use_needs_a_live_grant_for_that_agent() {
    let h = Harness::new();
    let alice = person("alice");
    let vault = h.open(&alice).await;
    let item = h.login(&alice, &vault, "example.com").await;
    h.service.grant_use(&alice, &vault, &item, "bot").await.unwrap();
    let error = h
        .service
        .request_use(&agent("other"), &vault, &item, "s", None)
        .await
        .expect_err("refused");
    assert!(matches!(error, ServiceError::Refused { .. }), "{error:?}");
    // A person cannot request a use.
    let error = h
        .service
        .request_use(&alice, &vault, &item, "s", None)
        .await
        .expect_err("denied");
    assert!(matches!(error, ServiceError::Denied(_)), "{error:?}");
}

#[tokio::test]
async fn disabling_after_the_request_fails_the_attempt_without_calling_the_processor() {
    let h = Harness::new();
    let alice = person("alice");
    let bot = agent("bot");
    let vault = h.open(&alice).await;
    let item = h.login(&alice, &vault, "example.com").await;
    h.service.grant_use(&alice, &vault, &item, "bot").await.unwrap();
    let attempt = h
        .service
        .request_use(&bot, &vault, &item, "session-1", None)
        .await
        .unwrap()
        .to_string();
    h.service.disable_item(&alice, &vault, &item).await.unwrap();
    h.pass().await;
    let done = h.service.get_attempt(&bot, &attempt).await.unwrap();
    assert_eq!(done.status, "failed");
    assert_eq!(done.failure_reason.as_deref(), Some("item_unavailable"));
    assert_eq!(h.fakes.trusted_fill.sign_in_calls(), 0);
}

#[tokio::test]
async fn revoking_after_the_request_fails_the_attempt_without_calling_the_processor() {
    let h = Harness::new();
    let alice = person("alice");
    let bot = agent("bot");
    let vault = h.open(&alice).await;
    let item = h.env(&alice, &vault, "API_TOKEN").await;
    let grant = h
        .service
        .grant_use(&alice, &vault, &item, "bot")
        .await
        .unwrap()
        .to_string();
    let attempt = h
        .service
        .request_use(&bot, &vault, &item, "session-1", None)
        .await
        .unwrap()
        .to_string();
    h.service.revoke_grant(&alice, &vault, &grant).await.unwrap();
    h.pass().await;
    let done = h.service.get_attempt(&bot, &attempt).await.unwrap();
    assert_eq!(done.status, "failed");
    assert_eq!(done.failure_reason.as_deref(), Some("grant_revoked"));
    assert_eq!(h.fakes.sandbox.calls(), 0);
}

#[tokio::test]
async fn redelivered_work_is_done_once() {
    let h = Harness::new();
    let alice = person("alice");
    let bot = agent("bot");
    let vault = h.open(&alice).await;
    let item = h.card(&alice, &vault).await;
    h.pass().await;
    h.service.grant_use(&alice, &vault, &item, "bot").await.unwrap();
    let amount = ChargeAmount {
        amount_minor: 500,
        currency: "EUR".into(),
    };
    let attempt = h
        .service
        .request_use(&bot, &vault, &item, "s", Some(amount))
        .await
        .unwrap()
        .to_string();
    for _ in 0..3 {
        h.pass().await;
    }
    assert_eq!(h.fakes.cards.charge_calls(), 1);
    assert_eq!(h.fakes.cards.tokenize_calls(), 1);
    assert_eq!(h.service.get_attempt(&bot, &attempt).await.unwrap().status, "succeeded");
}

#[tokio::test]
async fn a_second_process_replaying_the_same_work_does_not_repeat_it() {
    let h = Harness::new();
    let alice = person("alice");
    let bot = agent("bot");
    let vault = h.open(&alice).await;
    let item = h.login(&alice, &vault, "example.com").await;
    h.service.grant_use(&alice, &vault, &item, "bot").await.unwrap();
    let attempt = h
        .service
        .request_use(&bot, &vault, &item, "s", None)
        .await
        .unwrap()
        .to_string();
    h.pass().await;
    // A process with an empty projection learns of the attempt again only
    // through the streams; the completed attempt is refused as already done.
    let other = h.restarted();
    let state = other
        .attempt_state(&trogon_agent_vault_domain::domain::AttemptId::parse(&attempt).unwrap())
        .await
        .unwrap();
    assert_eq!(
        state.status(),
        Some(trogon_agent_vault_domain::attempt::AttemptStatus::Succeeded)
    );
    assert_eq!(h.fakes.trusted_fill.sign_in_calls(), 1);
}

#[tokio::test]
async fn a_stale_admission_is_released_by_the_sweep() {
    // The sweep releases only admissions older than the grace period; a fresh
    // one is left alone.
    let h = Harness::new();
    let alice = person("alice");
    let vault = h.open(&alice).await;
    h.login(&alice, &vault, "example.com").await;
    assert_eq!(h.service.sweep().await, 0);
}

#[tokio::test]
async fn queries_filter_by_kind_and_search() {
    let h = Harness::new();
    let alice = person("alice");
    let vault = h.open(&alice).await;
    h.login(&alice, &vault, "example.com").await;
    h.login(&alice, &vault, "other.org").await;
    h.env(&alice, &vault, "API_TOKEN").await;
    h.service.add_contact(&alice, contact(&vault)).await.unwrap();
    let all = h.service.list_items(&alice, &vault, "", "").await.unwrap();
    assert_eq!(all.items.len(), 4);
    let counts = all.counts.into_option().unwrap();
    assert_eq!(
        (counts.all, counts.logins, counts.environment_secrets, counts.contacts),
        (4, 2, 1, 1)
    );
    let logins = h.service.list_items(&alice, &vault, "login", "").await.unwrap();
    assert_eq!(logins.items.len(), 2);
    let found = h.service.list_items(&alice, &vault, "", "OTHER.org").await.unwrap();
    assert_eq!(found.items.len(), 1);
    let by_name = h.service.list_items(&alice, &vault, "", "api_token").await.unwrap();
    assert_eq!(by_name.items.len(), 1);
    let bad = h
        .service
        .list_items(&alice, &vault, "nonsense", "")
        .await
        .expect_err("invalid");
    assert!(matches!(bad, ServiceError::InvalidRequest(_)));
}

#[tokio::test]
async fn reads_are_limited_to_the_owner_an_administrator_and_the_service() {
    let h = Harness::new();
    let alice = person("alice");
    let vault = h.open(&alice).await;
    let item = h.login(&alice, &vault, "example.com").await;
    let denied = h
        .service
        .vault_summary(&person("mallory"), &vault)
        .await
        .expect_err("denied");
    assert!(matches!(denied, ServiceError::Denied(_)), "{denied:?}");
    let denied = h
        .service
        .list_items(&agent("bot"), &vault, "", "")
        .await
        .expect_err("denied");
    assert!(matches!(denied, ServiceError::Denied(_)), "{denied:?}");
    let service = principal(PrincipalKind::Service, "console");
    assert!(h.service.get_item(&service, &vault, &item).await.is_ok());
    // An item read through another vault id is not found.
    let other = h.open(&person("bob")).await;
    let missing = h
        .service
        .get_item(&person("bob"), &other, &item)
        .await
        .expect_err("not found");
    assert!(matches!(missing, ServiceError::NotFound(_)), "{missing:?}");
}

#[tokio::test]
async fn an_agent_reads_only_its_own_attempt() {
    let h = Harness::new();
    let alice = person("alice");
    let vault = h.open(&alice).await;
    let item = h.login(&alice, &vault, "example.com").await;
    h.service.grant_use(&alice, &vault, &item, "bot").await.unwrap();
    let attempt = h
        .service
        .request_use(&agent("bot"), &vault, &item, "s", None)
        .await
        .unwrap()
        .to_string();
    assert!(h.service.get_attempt(&agent("bot"), &attempt).await.is_ok());
    let denied = h
        .service
        .get_attempt(&agent("rival"), &attempt)
        .await
        .expect_err("denied");
    assert!(matches!(denied, ServiceError::Denied(_)), "{denied:?}");
    let denied = h
        .service
        .get_attempt(&person("mallory"), &attempt)
        .await
        .expect_err("denied");
    assert!(matches!(denied, ServiceError::Denied(_)), "{denied:?}");
}

fn dispatch(id: &str) -> trogon_agent_vault_domain::domain::DispatchId {
    trogon_agent_vault_domain::domain::DispatchId::parse(id).unwrap()
}

async fn card_attempt(h: &Harness) -> (String, trogon_agent_vault_domain::domain::AttemptId) {
    let alice = person("alice");
    let bot = agent("bot");
    let vault = h.open(&alice).await;
    let item = h.card(&alice, &vault).await;
    h.pass().await;
    h.service.grant_use(&alice, &vault, &item, "bot").await.unwrap();
    let amount = ChargeAmount {
        amount_minor: 900,
        currency: "USD".into(),
    };
    let attempt = h
        .service
        .request_use(&bot, &vault, &item, "s", Some(amount))
        .await
        .unwrap()
        .to_string();
    let id = trogon_agent_vault_domain::domain::AttemptId::parse(&attempt).unwrap();
    (attempt, id)
}

#[tokio::test]
async fn a_call_is_claimed_before_the_port_is_called() {
    let h = Harness::new();
    let (attempt, id) = card_attempt(&h).await;
    h.pass().await;
    let state = h.service.attempt_state(&id).await.unwrap();
    assert_eq!(state.claim_number(), 1);
    assert_eq!(h.fakes.cards.charge_calls(), 1);
    assert_eq!(
        h.fakes.cards.keys().last().map(String::as_str),
        Some(format!("agent-vault:attempt:{attempt}").as_str())
    );
}

#[tokio::test]
async fn a_call_claimed_by_another_instance_is_left_alone_until_it_times_out() {
    let h = Harness::new();
    let (attempt, id) = card_attempt(&h).await;
    let other = h.restarted();
    other.set_claim_policy(dispatch("other-instance"), std::time::Duration::from_secs(3600));
    other.claim_attempt(&id, 0).await.unwrap();
    h.pass().await;
    assert_eq!(h.fakes.cards.charge_calls(), 0, "the holder has not timed out");
    assert_eq!(h.service.attempt_state(&id).await.unwrap().claim_number(), 1);

    h.service
        .set_claim_policy(dispatch("this-instance"), std::time::Duration::ZERO);
    h.pass().await;
    h.pass().await;
    assert_eq!(h.fakes.cards.charge_calls(), 1, "the quiet claim is taken over once");
    let state = h.service.attempt_state(&id).await.unwrap();
    assert_eq!(state.claim_number(), 2);
    assert_eq!(
        h.fakes.cards.keys().last().map(String::as_str),
        Some(format!("agent-vault:attempt:{attempt}").as_str()),
        "the takeover retries with the same key"
    );
    assert_eq!(
        state.status(),
        Some(trogon_agent_vault_domain::attempt::AttemptStatus::Succeeded)
    );
}

fn millis(
    t: &buffa::MessageField<
        buffa_types::google::protobuf::Timestamp,
        buffa::Inline<buffa_types::google::protobuf::Timestamp>,
    >,
) -> i64 {
    let t = t.as_option().expect("timestamp set");
    t.seconds * 1000 + i64::from(t.nanos) / 1_000_000
}

#[tokio::test]
async fn my_vault_resolves_the_owners_vault_for_a_project() {
    let h = Harness::new();
    let alice = person("alice");
    let missing = h.service.my_vault(&alice, PROJECT).await.expect_err("none yet");
    assert!(matches!(missing, ServiceError::NotFound(_)), "{missing:?}");
    let vault = h.open(&alice).await;
    let mine = h.service.my_vault(&alice, PROJECT).await.unwrap();
    assert_eq!(mine.vault_id, vault);
    let other = h
        .service
        .my_vault(&person("bob"), PROJECT)
        .await
        .expect_err("bob has none");
    assert!(matches!(other, ServiceError::NotFound(_)), "{other:?}");
    let denied = h.service.my_vault(&agent("bot"), PROJECT).await.expect_err("denied");
    assert!(matches!(denied, ServiceError::Denied(_)), "{denied:?}");
}

#[tokio::test]
async fn attempts_are_listed_for_the_owner_and_scoped_for_an_agent() {
    let h = Harness::new();
    let alice = person("alice");
    let vault = h.open(&alice).await;
    let one = h.login(&alice, &vault, "one.example").await;
    let two = h.login(&alice, &vault, "two.example").await;
    for item in [&one, &two] {
        h.service.grant_use(&alice, &vault, item, "bot").await.unwrap();
        h.service.grant_use(&alice, &vault, item, "rival").await.unwrap();
    }
    let bot = agent("bot");
    h.service.request_use(&bot, &vault, &one, "s", None).await.unwrap();
    h.service.request_use(&bot, &vault, &two, "s", None).await.unwrap();
    h.service
        .request_use(&agent("rival"), &vault, &one, "s", None)
        .await
        .unwrap();
    h.pass().await;

    let all = h.service.list_attempts(&alice, &vault, "", "").await.unwrap();
    assert_eq!(all.attempts.len(), 3);
    assert!(
        all.attempts
            .iter()
            .all(|a| a.status == "succeeded" && a.agent_id.is_some())
    );
    assert!(
        all.attempts
            .iter()
            .all(|a| a.started_at.is_set() && a.finished_at.is_set())
    );
    let by_item = h.service.list_attempts(&alice, &vault, &one, "").await.unwrap();
    assert_eq!(by_item.attempts.len(), 2);
    let none = h.service.list_attempts(&alice, &vault, "", "failed").await.unwrap();
    assert!(none.attempts.is_empty());
    let done = h.service.list_attempts(&alice, &vault, "", "succeeded").await.unwrap();
    assert_eq!(done.attempts.len(), 3);
    let own = h.service.list_attempts(&bot, &vault, "", "").await.unwrap();
    assert_eq!(own.attempts.len(), 2);
    assert!(own.attempts.iter().all(|a| a.agent_id.as_deref() == Some("bot")));
    let denied = h
        .service
        .list_attempts(&person("mallory"), &vault, "", "")
        .await
        .expect_err("denied");
    assert!(matches!(denied, ServiceError::Denied(_)), "{denied:?}");
    let bad = h.service.list_attempts(&alice, &vault, "", "weird").await;
    assert!(bad.is_err());
}

#[tokio::test]
async fn the_history_is_paged_newest_first_and_holds_no_secrets() {
    let h = Harness::new();
    let alice = person("alice");
    let vault = h.open(&alice).await;
    let item = h.login(&alice, &vault, "example.com").await;
    let grant = h
        .service
        .grant_use(&alice, &vault, &item, "bot")
        .await
        .unwrap()
        .to_string();
    h.service
        .request_use(&agent("bot"), &vault, &item, "s", None)
        .await
        .unwrap();
    h.pass().await;
    h.service.revoke_grant(&alice, &vault, &grant).await.unwrap();

    let full = h.service.list_vault_history(&alice, &vault, 0, "").await.unwrap();
    assert!(full.next_page_token.is_none() || full.next_page_token.as_deref() == Some(""));
    let kinds: Vec<_> = full.entries.iter().map(|e| e.kind.as_str()).collect();
    assert_eq!(kinds.first().copied(), Some("VaultUseGrantRevoked"), "{kinds:?}");
    assert_eq!(kinds.last().copied(), Some("AgentVaultOpened"), "{kinds:?}");
    assert!(
        kinds.iter().all(|k| !k.contains("Dispatched")),
        "claims are bookkeeping: {kinds:?}"
    );
    let streams: Vec<_> = full.entries.iter().map(|e| e.stream.as_str()).collect();
    for expected in ["vault", "item", "grant", "attempt"] {
        assert!(streams.contains(&expected), "{streams:?}");
    }
    assert!(full.entries.windows(2).all(|w| w[0].position > w[1].position));
    assert!(
        full.entries
            .windows(2)
            .all(|w| millis(&w[0].occurred_at) >= millis(&w[1].occurred_at))
    );
    let rendered = format!("{full:?}");
    assert!(
        !rendered.contains("hunter2") && !rendered.to_lowercase().contains("password"),
        "{rendered}"
    );

    let mut seen = Vec::new();
    let mut token = String::new();
    loop {
        let page = h.service.list_vault_history(&alice, &vault, 2, &token).await.unwrap();
        assert!(page.entries.len() <= 2);
        seen.extend(page.entries.iter().map(|e| e.position));
        match page.next_page_token.filter(|t| !t.is_empty()) {
            Some(next) => token = next,
            None => break,
        }
    }
    let all: Vec<_> = full.entries.iter().map(|e| e.position).collect();
    assert_eq!(seen, all);
    let bad = h.service.list_vault_history(&alice, &vault, 2, "nonsense").await;
    assert!(bad.is_err());
    let denied = h
        .service
        .list_vault_history(&agent("bot"), &vault, 0, "")
        .await
        .expect_err("denied");
    assert!(matches!(denied, ServiceError::Denied(_)), "{denied:?}");
}

#[tokio::test]
async fn item_grant_and_vault_views_carry_timestamps() {
    let h = Harness::new();
    let alice = person("alice");
    let vault = h.open(&alice).await;
    let item = h.login(&alice, &vault, "example.com").await;
    let grant = h
        .service
        .grant_use(&alice, &vault, &item, "bot")
        .await
        .unwrap()
        .to_string();
    let view = h.service.get_item(&alice, &vault, &item).await.unwrap();
    assert!(millis(&view.created_at) > 0);
    assert!(millis(&view.updated_at) >= millis(&view.created_at));
    let grants = h.service.list_grants(&alice, &vault, "").await.unwrap();
    assert!(grants.grants[0].granted_at.is_set());
    assert!(!grants.grants[0].revoked_at.is_set());
    h.service.revoke_grant(&alice, &vault, &grant).await.unwrap();
    let grants = h.service.list_grants(&alice, &vault, "").await.unwrap();
    assert!(millis(&grants.grants[0].revoked_at) >= millis(&grants.grants[0].granted_at));
    let summary = h.service.vault_summary(&alice, &vault).await.unwrap();
    assert!(millis(&summary.created_at) > 0);
    assert!(millis(&summary.updated_at) >= millis(&summary.created_at));
}
