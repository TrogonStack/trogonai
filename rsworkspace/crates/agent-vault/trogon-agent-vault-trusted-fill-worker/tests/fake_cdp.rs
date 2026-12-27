//! The worker against a fake DevTools server that records every command.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use support::{
    ADDRESS_TOKENS, CITY, CONTACT_VALUES, COUNTRY_NAME, EMAIL, FULL_NAME, FakeBrowser, FakePasswords, LINE1, OnSubmit,
    PASSWORD, PHONE, POSTAL_CODE, contact_request, fast, memory_ledger, sign_in_request,
};
use trogon_agent_vault_trusted_fill_worker::TrustedFillWorker;
use trogon_agent_vault_trusted_fill_worker::directory::TemplateDirectory;
use trogonai_proto::agent_vault::TrustedFillReplyCase;
use trogonai_proto::agent_vault::processor_v1alpha1 as proto;
use trogonai_proto::agent_vault::types_v1alpha1::VaultUseFailureReason;

const SIGNED_IN: &str = "https://example.com/account";
const LOGIN: &str = "https://example.com/login";

fn worker(browser: &FakeBrowser, passwords: &FakePasswords) -> TrustedFillWorker {
    let directory = TemplateDirectory::new(browser.directory_template()).unwrap();
    TrustedFillWorker::new(
        Arc::new(directory),
        Arc::new(passwords.clone()),
        fast(),
        memory_ledger(),
    )
}

fn failure(reply: &proto::TrustedFillReply) -> VaultUseFailureReason {
    let Some(TrustedFillReplyCase::Failed(failed)) = &reply.outcome else {
        panic!("expected a failure, got {reply:?}");
    };
    failed.reason.as_known().expect("a known reason")
}

fn is_done(reply: &proto::TrustedFillReply) -> bool {
    matches!(reply.outcome, Some(TrustedFillReplyCase::Done(_)))
}

fn signed_in() -> OnSubmit {
    OnSubmit::SignedIn {
        url: SIGNED_IN.to_owned(),
    }
}

#[tokio::test]
async fn a_sign_in_types_the_username_and_password_and_reports_done() {
    let browser = FakeBrowser::start(LOGIN, signed_in()).await;
    let passwords = FakePasswords::holding(PASSWORD);
    let reply = worker(&browser, &passwords)
        .execute(sign_in_request("k1", "page-1"))
        .await;
    assert!(is_done(&reply), "{reply:?}");
    assert_eq!(browser.submissions(), 1);
    browser.assert_password_only_typed();
}

#[tokio::test]
async fn the_password_is_only_ever_in_input_insert_text() {
    let browser = FakeBrowser::start(LOGIN, OnSubmit::FormAgain).await;
    let passwords = FakePasswords::holding(PASSWORD);
    // Even a refused login goes through the same typing path.
    let reply = worker(&browser, &passwords)
        .execute(sign_in_request("k1", "page-1"))
        .await;
    assert_eq!(
        failure(&reply),
        VaultUseFailureReason::VAULT_USE_FAILURE_REASON_CREDENTIALS_REJECTED
    );
    browser.assert_password_only_typed();
    let reply_text = format!("{reply:?}");
    assert!(!reply_text.contains(PASSWORD));
}

#[tokio::test]
async fn a_page_on_another_origin_is_refused_before_anything_is_typed() {
    for url in [
        "http://example.com/login",       // scheme
        "https://example.com:8443/login", // port
        "https://evil.example/login",     // host
        "https://example.com.evil.test/", // look-alike host
        "about:blank",                    // no web origin
    ] {
        let browser = FakeBrowser::start(url, signed_in()).await;
        let passwords = FakePasswords::holding(PASSWORD);
        let reply = worker(&browser, &passwords)
            .execute(sign_in_request("k1", "page-1"))
            .await;
        assert_eq!(
            failure(&reply),
            VaultUseFailureReason::VAULT_USE_FAILURE_REASON_FILL_INCOMPLETE,
            "{url}"
        );
        assert!(browser.typed().is_empty(), "{url}: nothing is typed");
        assert_eq!(
            passwords.reads.load(Ordering::SeqCst),
            0,
            "{url}: the secret is not read"
        );
        assert!(
            browser
                .commands()
                .iter()
                .all(|c| c.method == "Page.getNavigationHistory")
        );
    }
}

#[tokio::test]
async fn a_page_that_moves_after_the_username_never_gets_the_password() {
    let browser = FakeBrowser::start(LOGIN, signed_in())
        .await
        .navigating_after_username("https://evil.example/login");
    let passwords = FakePasswords::holding(PASSWORD);
    let reply = worker(&browser, &passwords)
        .execute(sign_in_request("k1", "page-1"))
        .await;
    assert_eq!(
        failure(&reply),
        VaultUseFailureReason::VAULT_USE_FAILURE_REASON_FILL_INCOMPLETE
    );
    assert_eq!(browser.submissions(), 0);
    let typed = browser.typed();
    assert!(!typed.iter().any(|t| t == PASSWORD), "the password was not typed");
}

#[tokio::test]
async fn a_repeat_with_the_same_key_does_not_type_twice() {
    let browser = FakeBrowser::start(LOGIN, signed_in()).await;
    let passwords = FakePasswords::holding(PASSWORD);
    let worker = worker(&browser, &passwords);
    assert!(is_done(&worker.execute(sign_in_request("same", "page-1")).await));
    let typed_once = browser.typed();
    let commands_once = browser.commands().len();
    assert!(is_done(&worker.execute(sign_in_request("same", "page-1")).await));
    assert_eq!(browser.typed(), typed_once, "the repeat typed nothing");
    assert_eq!(browser.commands().len(), commands_once, "the repeat sent no command");
    assert_eq!(browser.submissions(), 1);
    assert_eq!(passwords.reads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_repeat_gets_the_same_failure_without_typing_again() {
    let browser = FakeBrowser::start(LOGIN, OnSubmit::FormAgain).await;
    let passwords = FakePasswords::holding(PASSWORD);
    let worker = worker(&browser, &passwords);
    let first = worker.execute(sign_in_request("same", "page-1")).await;
    let second = worker.execute(sign_in_request("same", "page-1")).await;
    assert_eq!(failure(&first), failure(&second));
    assert_eq!(browser.submissions(), 1);
}

#[tokio::test]
async fn a_different_key_is_a_new_attempt() {
    let browser = FakeBrowser::start(LOGIN, OnSubmit::FormAgain).await;
    let passwords = FakePasswords::holding(PASSWORD);
    let worker = worker(&browser, &passwords);
    worker.execute(sign_in_request("one", "page-1")).await;
    worker.execute(sign_in_request("two", "page-1")).await;
    assert_eq!(browser.submissions(), 2);
}

#[tokio::test]
async fn a_refusal_before_typing_can_be_retried_under_the_same_key() {
    let browser = FakeBrowser::start("https://evil.example/", signed_in()).await;
    let passwords = FakePasswords::holding(PASSWORD);
    let worker = worker(&browser, &passwords);
    worker.execute(sign_in_request("same", "page-1")).await;
    let after = browser.commands().len();
    worker.execute(sign_in_request("same", "page-1")).await;
    assert!(browser.commands().len() > after, "the retry looked at the page again");
}

#[tokio::test]
async fn a_missing_secret_is_unavailable_and_nothing_is_typed() {
    let browser = FakeBrowser::start(LOGIN, signed_in()).await;
    let passwords = FakePasswords::empty();
    let reply = worker(&browser, &passwords)
        .execute(sign_in_request("k1", "page-1"))
        .await;
    assert_eq!(
        failure(&reply),
        VaultUseFailureReason::VAULT_USE_FAILURE_REASON_SECRET_UNAVAILABLE
    );
    assert!(browser.typed().is_empty());
}

#[tokio::test]
async fn a_page_without_the_form_is_incomplete_and_nothing_is_typed() {
    let browser = FakeBrowser::start(LOGIN, signed_in()).await.without_username_field();
    let passwords = FakePasswords::holding(PASSWORD);
    let reply = worker(&browser, &passwords)
        .execute(sign_in_request("k1", "page-1"))
        .await;
    assert_eq!(
        failure(&reply),
        VaultUseFailureReason::VAULT_USE_FAILURE_REASON_FILL_INCOMPLETE
    );
    assert!(browser.typed().is_empty());
}

#[tokio::test]
async fn the_browsers_error_page_is_an_unreachable_site() {
    let browser = FakeBrowser::start(LOGIN, OnSubmit::Unreachable).await;
    let passwords = FakePasswords::holding(PASSWORD);
    let reply = worker(&browser, &passwords)
        .execute(sign_in_request("k1", "page-1"))
        .await;
    assert_eq!(
        failure(&reply),
        VaultUseFailureReason::VAULT_USE_FAILURE_REASON_SITE_UNREACHABLE
    );
}

#[tokio::test]
async fn an_unknown_session_and_a_missing_browser_are_incomplete() {
    let browser = FakeBrowser::start(LOGIN, signed_in()).await;
    let passwords = FakePasswords::holding(PASSWORD);
    let worker = worker(&browser, &passwords);
    let reply = worker.execute(sign_in_request("k1", "../etc")).await;
    assert_eq!(
        failure(&reply),
        VaultUseFailureReason::VAULT_USE_FAILURE_REASON_FILL_INCOMPLETE
    );
    let directory = TemplateDirectory::new("ws://127.0.0.1:1/devtools/page/{session}").unwrap();
    let dead = TrustedFillWorker::new(Arc::new(directory), Arc::new(passwords), fast(), memory_ledger());
    let reply = dead.execute(sign_in_request("k2", "page-1")).await;
    assert_eq!(
        failure(&reply),
        VaultUseFailureReason::VAULT_USE_FAILURE_REASON_FILL_INCOMPLETE
    );
}

#[tokio::test]
async fn a_request_without_an_action_is_refused() {
    let browser = FakeBrowser::start(LOGIN, signed_in()).await;
    let worker = worker(&browser, &FakePasswords::holding(PASSWORD));
    let reply = worker.execute(proto::TrustedFillRequest { action: None }).await;
    assert_eq!(
        failure(&reply),
        VaultUseFailureReason::VAULT_USE_FAILURE_REASON_FILL_INCOMPLETE
    );
    assert!(browser.commands().is_empty());
}

const ORIGIN: &str = "https://example.com";

async fn contact_page() -> FakeBrowser {
    FakeBrowser::start("https://example.com/checkout", signed_in())
        .await
        .with_contact_form()
}

fn tokens(browser: &FakeBrowser) -> Vec<(String, String)> {
    browser.contact_typed()
}

#[tokio::test]
async fn a_contact_fill_types_each_value_into_its_field_and_does_not_submit() {
    let browser = contact_page().await;
    let reply = worker(&browser, &FakePasswords::empty())
        .execute(contact_request("c1", "page-1", ORIGIN, false))
        .await;
    assert!(is_done(&reply), "{reply:?}");
    let expected: Vec<(String, String)> = ["name", "email", "tel"]
        .into_iter()
        .chain(ADDRESS_TOKENS)
        .zip(CONTACT_VALUES)
        .map(|(token, value)| (token.to_owned(), value.to_owned()))
        .collect();
    assert_eq!(tokens(&browser), expected);
    assert_eq!(browser.submissions(), 0, "the form is not submitted unless asked");
}

#[tokio::test]
async fn a_contact_fill_submits_only_when_the_request_says_so() {
    let browser = contact_page().await;
    let reply = worker(&browser, &FakePasswords::empty())
        .execute(contact_request("c1", "page-1", ORIGIN, true))
        .await;
    assert!(is_done(&reply), "{reply:?}");
    assert_eq!(browser.submissions(), 1);
}

#[tokio::test]
async fn contact_values_are_only_ever_in_input_insert_text() {
    let browser = contact_page().await;
    worker(&browser, &FakePasswords::empty())
        .execute(contact_request("c1", "page-1", ORIGIN, false))
        .await;
    for command in browser.commands().iter().filter(|c| c.method != "Input.insertText") {
        let text = command.params.to_string();
        for value in [FULL_NAME, EMAIL, PHONE, LINE1, CITY, POSTAL_CODE] {
            assert!(!text.contains(value), "a contact value leaked into {}", command.method);
        }
    }
    let typed: Vec<String> = browser
        .commands()
        .iter()
        .filter(|c| c.method == "Input.insertText")
        .map(|c| c.params["text"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(typed, CONTACT_VALUES);
}

#[tokio::test]
async fn a_contact_fill_on_another_origin_types_nothing() {
    for url in [
        "http://example.com/checkout",
        "https://evil.example/checkout",
        "about:blank",
    ] {
        let browser = FakeBrowser::start(url, signed_in()).await.with_contact_form();
        let reply = worker(&browser, &FakePasswords::empty())
            .execute(contact_request("c1", "page-1", ORIGIN, true))
            .await;
        assert_eq!(
            failure(&reply),
            VaultUseFailureReason::VAULT_USE_FAILURE_REASON_FILL_INCOMPLETE,
            "{url}"
        );
        assert!(browser.typed().is_empty(), "{url}");
        assert_eq!(browser.submissions(), 0, "{url}");
    }
}

#[tokio::test]
async fn a_missing_or_ambiguous_contact_field_types_nothing() {
    for (token, count) in [
        ("tel", 0),
        ("email", 2),
        ("address-line2", 0),
        ("postal-code", 0),
        ("address-level1", 2),
        ("country", 0),
    ] {
        let browser = contact_page().await.with_contact_field(token, count);
        let reply = worker(&browser, &FakePasswords::empty())
            .execute(contact_request("c1", "page-1", ORIGIN, false))
            .await;
        assert_eq!(
            failure(&reply),
            VaultUseFailureReason::VAULT_USE_FAILURE_REASON_FILL_INCOMPLETE,
            "{token} x{count}"
        );
        assert!(browser.typed().is_empty(), "{token} x{count}");
    }
}

#[tokio::test]
async fn a_country_falls_back_to_a_country_name_field_typed_as_the_english_name() {
    let browser = contact_page()
        .await
        .with_contact_field("country", 0)
        .with_contact_field("country-name", 1);
    let reply = worker(&browser, &FakePasswords::empty())
        .execute(contact_request("c1", "page-1", ORIGIN, false))
        .await;
    assert!(is_done(&reply), "{reply:?}");
    let typed = tokens(&browser);
    assert_eq!(
        typed.last(),
        Some(&("country-name".to_owned(), COUNTRY_NAME.to_owned()))
    );
    assert_eq!(typed.len(), CONTACT_VALUES.len());
}

#[tokio::test]
async fn an_ambiguous_country_code_field_is_not_guessed_around_with_the_name_field() {
    let browser = contact_page()
        .await
        .with_contact_field("country", 2)
        .with_contact_field("country-name", 1);
    let reply = worker(&browser, &FakePasswords::empty())
        .execute(contact_request("c1", "page-1", ORIGIN, false))
        .await;
    assert_eq!(
        failure(&reply),
        VaultUseFailureReason::VAULT_USE_FAILURE_REASON_FILL_INCOMPLETE
    );
    assert!(browser.typed().is_empty());
}

#[tokio::test]
async fn a_contact_with_no_address_fills_only_the_fields_it_carries() {
    let browser = FakeBrowser::start("https://example.com/checkout", signed_in())
        .await
        .with_contact_field("name", 1)
        .with_contact_field("email", 1);
    let mut request = contact_request("c1", "page-1", ORIGIN, false);
    if let Some(trogonai_proto::agent_vault::TrustedFillRequestCase::FillContact(contact)) = &mut request.action {
        contact.phone = None;
        contact.postal_address = Default::default();
    }
    let reply = worker(&browser, &FakePasswords::empty()).execute(request).await;
    assert!(is_done(&reply), "{reply:?}");
    assert_eq!(browser.typed().len(), 2);
}

#[tokio::test]
async fn a_page_that_moves_during_a_contact_fill_stops_it_and_is_not_retyped() {
    let browser = contact_page()
        .await
        .navigating_after_contact("https://evil.example/checkout");
    let worker = worker(&browser, &FakePasswords::empty());
    let first = worker.execute(contact_request("c1", "page-1", ORIGIN, true)).await;
    assert_eq!(
        failure(&first),
        VaultUseFailureReason::VAULT_USE_FAILURE_REASON_FILL_INCOMPLETE
    );
    assert_eq!(
        browser.typed().len(),
        1,
        "only the first value went in before the page moved"
    );
    assert_eq!(browser.submissions(), 0);
    // The failure is recorded: the same key does not type into the form again.
    let second = worker.execute(contact_request("c1", "page-1", ORIGIN, true)).await;
    assert_eq!(failure(&second), failure(&first));
    assert_eq!(browser.typed().len(), 1);
}

#[tokio::test]
async fn a_contact_repeat_with_the_same_key_does_not_type_twice() {
    let browser = contact_page().await;
    let worker = worker(&browser, &FakePasswords::empty());
    assert!(is_done(
        &worker.execute(contact_request("c1", "page-1", ORIGIN, false)).await
    ));
    assert!(is_done(
        &worker.execute(contact_request("c1", "page-1", ORIGIN, false)).await
    ));
    assert_eq!(browser.typed().len(), CONTACT_VALUES.len());
}

#[tokio::test]
async fn a_contact_request_without_an_origin_or_any_field_is_refused() {
    let browser = contact_page().await;
    let worker = worker(&browser, &FakePasswords::empty());
    let mut request = contact_request("c1", "page-1", ORIGIN, false);
    if let Some(trogonai_proto::agent_vault::TrustedFillRequestCase::FillContact(contact)) = &mut request.action {
        contact.allowed_origin = None;
    }
    let reply = worker.execute(request).await;
    assert_eq!(
        failure(&reply),
        VaultUseFailureReason::VAULT_USE_FAILURE_REASON_FILL_INCOMPLETE
    );
    assert!(browser.commands().is_empty());
}
