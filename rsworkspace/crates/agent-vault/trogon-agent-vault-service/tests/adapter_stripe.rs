//! The Stripe-compatible adapter against a mock HTTP API.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::json;
use trogon_agent_vault_domain::domain::{
    AttemptId, CardRejectionReason, Currency, IdempotencyKey, Money, ProcessorTokenRef, UseFailureReason,
};
use trogon_agent_vault_service::adapters::stripe::{StripeConfig, StripeProcessor};
use trogon_agent_vault_service::plaintext::CaptureHandle;
use trogon_agent_vault_service::ports::{CardCaptureProcessor, CardCheck, PaymentProcessor, PortError};
use trogon_std::SecretString;
use wiremock::matchers::{body_string_contains, header, header_exists, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const KEY: &str = "sk_test_canary_8d41c0";

fn processor(server: &MockServer) -> StripeProcessor {
    let config = StripeConfig::new(&server.uri(), SecretString::new(KEY).unwrap()).unwrap();
    StripeProcessor::new(config).unwrap().with_clock(|| (2026, 12))
}

fn card(exp_year: u32) -> serde_json::Value {
    json!({"id": "pm_1", "type": "card", "customer": "cus_9",
           "card": {"last4": "4242", "exp_month": 11, "exp_year": exp_year}})
}

fn token() -> ProcessorTokenRef {
    ProcessorTokenRef::parse("pm_1").unwrap()
}

fn key() -> IdempotencyKey {
    IdempotencyKey::for_attempt(&AttemptId::parse(&format!("att_{}", uuid::Uuid::now_v7())).unwrap())
}

fn amount() -> Money {
    Money::new(1250, Currency::parse("USD").unwrap()).unwrap()
}

#[tokio::test]
async fn tokenizes_a_payment_method_handle() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/payment_methods/pm_1"))
        .and(header("authorization", format!("Bearer {KEY}").as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(card(2030)))
        .mount(&server)
        .await;
    let card = processor(&server)
        .tokenize(&CaptureHandle::parse("pm_1").unwrap(), &key())
        .await
        .unwrap();
    assert_eq!(card.token_ref.as_str(), "pm_1");
    assert_eq!(card.last_four.as_str(), "4242");
    assert_eq!((card.expiry.month(), card.expiry.year()), (11, 2030));
}

#[tokio::test]
async fn tokenizes_a_setup_intent_handle() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/setup_intents/seti_1"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"status": "succeeded", "payment_method": "pm_1"})),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/payment_methods/pm_1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(card(2030)))
        .mount(&server)
        .await;
    let card = processor(&server)
        .tokenize(&CaptureHandle::parse("seti_1").unwrap(), &key())
        .await
        .unwrap();
    assert_eq!(card.token_ref.as_str(), "pm_1");
}

#[tokio::test]
async fn an_unfinished_setup_intent_is_rejected_and_a_server_error_is_unavailable() {
    let server = MockServer::start().await;
    Mock::given(path("/v1/setup_intents/seti_1"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"status": "requires_action", "payment_method": null})),
        )
        .mount(&server)
        .await;
    Mock::given(path("/v1/setup_intents/seti_2"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;
    let processor = processor(&server);
    let rejected = processor
        .tokenize(&CaptureHandle::parse("seti_1").unwrap(), &key())
        .await;
    assert!(matches!(rejected, Err(PortError::Rejected(_))));
    let unavailable = processor
        .tokenize(&CaptureHandle::parse("seti_2").unwrap(), &key())
        .await;
    assert!(matches!(unavailable, Err(PortError::Unavailable(_))));
}

#[tokio::test]
async fn verify_maps_missing_expired_and_non_card_methods() {
    let server = MockServer::start().await;
    Mock::given(path("/v1/payment_methods/pm_1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(card(2030)))
        .mount(&server)
        .await;
    Mock::given(path("/v1/payment_methods/pm_old"))
        .respond_with(ResponseTemplate::new(200).set_body_json(card(2020)))
        .mount(&server)
        .await;
    Mock::given(path("/v1/payment_methods/pm_gone"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({"error": {"code": "resource_missing"}})))
        .mount(&server)
        .await;
    Mock::given(path("/v1/payment_methods/pm_bank"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": "pm_bank", "type": "us_bank_account"})))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/setup_intents"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": "seti_1", "status": "succeeded"})))
        .mount(&server)
        .await;
    let processor = processor(&server);
    let verify = |id: &'static str| {
        let processor = processor.clone();
        async move { processor.verify(&ProcessorTokenRef::parse(id).unwrap(), &key()).await }
    };
    assert_eq!(verify("pm_1").await.unwrap(), CardCheck::Verified);
    assert_eq!(
        verify("pm_old").await.unwrap(),
        CardCheck::Rejected(CardRejectionReason::Expired)
    );
    assert_eq!(
        verify("pm_gone").await.unwrap(),
        CardCheck::Rejected(CardRejectionReason::Inactive)
    );
    assert_eq!(
        verify("pm_bank").await.unwrap(),
        CardCheck::Rejected(CardRejectionReason::UnsupportedCard)
    );
}

#[tokio::test]
async fn verify_confirms_a_setup_intent_for_off_session_use_with_the_key() {
    let key = key();
    let server = MockServer::start().await;
    Mock::given(path("/v1/payment_methods/pm_1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(card(2030)))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/setup_intents"))
        .and(header("idempotency-key", key.as_str()))
        .and(body_string_contains("payment_method=pm_1"))
        .and(body_string_contains("confirm=true"))
        .and(body_string_contains("usage=off_session"))
        .and(body_string_contains("customer=cus_9"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": "seti_1", "status": "succeeded"})))
        .expect(1)
        .mount(&server)
        .await;
    let check = processor(&server).verify(&token(), &key).await.unwrap();
    assert_eq!(check, CardCheck::Verified);
}

#[tokio::test]
async fn verify_reports_a_declined_confirmation_as_a_rejection() {
    let server = MockServer::start().await;
    Mock::given(path("/v1/payment_methods/pm_1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(card(2030)))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/setup_intents"))
        .respond_with(
            ResponseTemplate::new(402).set_body_json(json!({"error": {"type": "card_error", "code": "card_declined"}})),
        )
        .mount(&server)
        .await;
    let check = processor(&server).verify(&token(), &key()).await.unwrap();
    assert_eq!(check, CardCheck::Rejected(CardRejectionReason::Declined));
}

#[tokio::test]
async fn verify_needing_authentication_is_a_rejection_and_a_server_error_is_retryable() {
    let server = MockServer::start().await;
    Mock::given(path("/v1/payment_methods/pm_1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(card(2030)))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/setup_intents"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": "seti_1", "status": "requires_action"})))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/setup_intents"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;
    let processor = processor(&server);
    assert_eq!(
        processor.verify(&token(), &key()).await.unwrap(),
        CardCheck::Rejected(CardRejectionReason::Declined)
    );
    assert!(matches!(
        processor.verify(&token(), &key()).await,
        Err(PortError::Unavailable(_))
    ));
}

#[tokio::test]
async fn charge_sends_the_amount_and_the_idempotency_key() {
    let key = key();
    let server = MockServer::start().await;
    Mock::given(path("/v1/payment_methods/pm_1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(card(2030)))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/payment_intents"))
        .and(header("idempotency-key", key.as_str()))
        .and(body_string_contains("amount=1250"))
        .and(body_string_contains("currency=usd"))
        .and(body_string_contains("payment_method=pm_1"))
        .and(body_string_contains("customer=cus_9"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": "pi_1", "status": "succeeded"})))
        .expect(1)
        .mount(&server)
        .await;
    let charge = processor(&server)
        .charge_with_key(&token(), &amount(), &key)
        .await
        .unwrap();
    assert_eq!(charge.as_str(), "pi_1");
}

#[tokio::test]
async fn charge_maps_declines_and_outages() {
    let server = MockServer::start().await;
    Mock::given(path("/v1/payment_methods/pm_1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(card(2030)))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/payment_intents"))
        .and(header_exists("authorization"))
        .respond_with(
            ResponseTemplate::new(402).set_body_json(json!({"error": {"type": "card_error", "code": "card_declined"}})),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/payment_intents"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    let processor = processor(&server);
    assert_eq!(
        processor.charge_with_key(&token(), &amount(), &key()).await,
        Err(UseFailureReason::CardDeclined)
    );
    assert_eq!(
        processor.charge_with_key(&token(), &amount(), &key()).await,
        Err(UseFailureReason::ProcessorUnavailable)
    );
}

#[tokio::test]
async fn forget_detaches_and_tolerates_an_unknown_token() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/payment_methods/pm_1/detach"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": "pm_1"})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/payment_methods/pm_gone/detach"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({"error": {"code": "resource_missing"}})))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/payment_methods/pm_free/detach"))
        .respond_with(
            ResponseTemplate::new(400).set_body_json(json!({"error": {"code": "payment_method_not_attached"}})),
        )
        .mount(&server)
        .await;
    let processor = processor(&server);
    for id in ["pm_1", "pm_gone", "pm_free"] {
        processor
            .forget(&ProcessorTokenRef::parse(id).unwrap(), &key())
            .await
            .unwrap();
    }
}

#[test]
fn the_config_reads_the_key_from_a_named_variable_and_hides_it() {
    // SAFETY: the variable name is unique to this test.
    unsafe { std::env::set_var("AGENT_VAULT_TEST_STRIPE_KEY", KEY) };
    let config = StripeConfig::from_env("https://api.example.test/", "AGENT_VAULT_TEST_STRIPE_KEY").unwrap();
    assert!(!format!("{config:?}").contains(KEY));
    assert!(StripeConfig::from_env("https://api.example.test/", "AGENT_VAULT_TEST_STRIPE_UNSET").is_err());
    assert!(StripeConfig::from_env("not a url", "AGENT_VAULT_TEST_STRIPE_KEY").is_err());
}
