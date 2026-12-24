use std::num::NonZeroU64;

use checkout_verification::{
    Event, State,
    provider::{DispatchUnavailable, Error, Phase, Process, Request},
};
use ed25519_dalek::{Signer, SigningKey};

const PAYMENT: &str =
    r#"{"order":"order-1","attempt":"attempt-1","amount_minor":1999,"currency":"USD"}"#;

fn response(request: &Request, result: &str) -> String {
    let id = request.request_id();
    format!(r#"{{"result":"checkout.{result}.v1","request_id":"{id}","payment":{PAYMENT},"provider_reference":"provider-{id}"}}"#)
}

fn key() -> SigningKey {
    let mut seed = [0; 32];
    getrandom::fill(&mut seed).unwrap();
    SigningKey::from_bytes(&seed)
}

fn window() -> NonZeroU64 {
    NonZeroU64::new(5).unwrap()
}

fn start(key: &SigningKey) -> (Process, Request) {
    let (process, event, request) = Process::start(
        "order-1",
        "attempt-1",
        NonZeroU64::new(1999).unwrap(),
        "USD",
        key.verifying_key(),
        10,
        window(),
    )
    .unwrap();
    let id = request.request_id();
    assert_eq!(id.len(), 32);
    assert_eq!(event, Event::Requested);
    assert_eq!(process.state(), State::Pending);
    assert_eq!(process.phase(), Phase::Authorizing { deadline: 15 });
    let wire = serde_json::to_value(&request).unwrap();
    assert_eq!(wire["operation"], "checkout.authorize.v1");
    assert_eq!(wire["request_id"], id);
    assert_eq!(wire["payment"], serde_json::from_str::<serde_json::Value>(PAYMENT).unwrap());
    assert_eq!(wire["deadline"], 15);
    assert_eq!(wire["effect_key"].as_str().unwrap().len(), 64);
    assert!(wire.get("authorization_id").is_none());
    (process, request)
}

#[test]
fn provider_request_has_no_implicit_dispatch() {
    let signer = key();
    let (_, request) = start(&signer);
    assert_eq!(request.dispatch(), Err(DispatchUnavailable));
}

fn deliver(process: &mut Process, key: &SigningKey, body: &str) -> Result<Event, Error> {
    process.callback(body.as_bytes(), &key.sign(body.as_bytes()))
}

#[test]
fn explicit_capture_and_authenticated_reply_are_required() {
    let signer = key();
    let (mut process, auth) = start(&signer);
    assert_eq!(
        process.request_capture(window()).unwrap_err(),
        Error::Unexpected
    );
    assert_eq!(
        deliver(&mut process, &signer, &response(&auth, "captured")),
        Err(Error::Unexpected)
    );
    assert_eq!(
        deliver(&mut process, &signer, &response(&auth, "authorized")),
        Ok(Event::Authorized)
    );
    assert_eq!(process.phase(), Phase::AwaitCapture);
    for result in ["captured", "declined", "authorized"] {
        assert_eq!(
            deliver(&mut process, &signer, &response(&auth, result)),
            Err(Error::Unexpected)
        );
    }
    process.advance_to(12).unwrap();
    let capture = process.request_capture(window()).unwrap();
    let id = capture.request_id();
    assert_ne!(id, auth.request_id());
    assert_eq!(
        deliver(&mut process, &signer, &response(&auth, "captured")),
        Err(Error::Correlation)
    );
    let wire = serde_json::to_value(&capture).unwrap();
    assert_eq!(wire["operation"], "checkout.capture.v1");
    assert_eq!(wire["request_id"], id);
    assert_eq!(wire["payment"], serde_json::from_str::<serde_json::Value>(PAYMENT).unwrap());
    assert_eq!(wire["authorization_id"], format!("provider-{}", auth.request_id()));
    assert_eq!(wire["deadline"], 17);
    assert_eq!(wire["effect_key"].as_str().unwrap().len(), 64);
    assert_eq!(process.state(), State::Authorized);
    assert_eq!(
        process.request_capture(window()).unwrap_err(),
        Error::Unexpected
    );
    assert_eq!(
        deliver(&mut process, &key(), &response(&capture, "captured")),
        Err(Error::Authentication)
    );
    assert_eq!(process.state(), State::Authorized);
    assert_eq!(
        deliver(&mut process, &signer, &response(&capture, "captured")),
        Ok(Event::Captured)
    );
    assert_eq!(process.state(), State::Captured);
    for result in ["captured", "declined", "authorized"] {
        assert_eq!(
            deliver(&mut process, &signer, &response(&capture, result)),
            Err(Error::Unexpected)
        );
    }
    assert_eq!(process.phase(), Phase::Done);
}

#[test]
fn silence_never_invents_provider_success_or_retries() {
    let signer = key();
    let (mut process, auth) = start(&signer);
    assert_eq!(process.advance_to(14), Ok(None));
    assert_eq!(process.advance_to(13), Err(Error::Clock));
    assert_eq!(process.advance_to(15), Ok(Some(Event::TimedOut)));
    assert_eq!(process.advance_to(15), Ok(None));
    assert_eq!(process.advance_to(50), Ok(None));
    assert_eq!(process.phase(), Phase::ReconcileAuthorization);
    assert_eq!(process.state(), State::Uncertain);
    assert_eq!(
        process.request_capture(window()).unwrap_err(),
        Error::Unexpected
    );
    assert_eq!(
        deliver(&mut process, &signer, &response(&auth, "authorized")),
        Ok(Event::Authorized)
    );
    let capture = process.request_capture(window()).unwrap();
    assert_eq!(process.advance_to(55), Ok(None));
    assert_eq!(process.advance_to(u64::MAX), Ok(None));
    assert_eq!(process.phase(), Phase::ReconcileCapture);
    assert_eq!(process.state(), State::Authorized);
    assert_eq!(
        process.request_capture(window()).unwrap_err(),
        Error::Unexpected
    );
    assert_eq!(
        deliver(&mut process, &signer, &response(&capture, "captured")),
        Ok(Event::Captured)
    );
}

#[test]
fn refusal_is_terminal_before_or_after_timeout() {
    let signer = key();
    for now in [11, 16] {
        let (mut process, auth) = start(&signer);
        process.advance_to(now).unwrap();
        assert_eq!(
            deliver(&mut process, &signer, &response(&auth, "declined")),
            Ok(Event::Declined)
        );
        for result in ["declined", "authorized", "captured"] {
            assert_eq!(
                deliver(&mut process, &signer, &response(&auth, result)),
                Err(Error::Unexpected)
            );
        }
        assert_eq!(
            process.request_capture(window()).unwrap_err(),
            Error::Unexpected
        );
        assert_eq!(process.state(), State::Declined);
        assert_eq!(process.phase(), Phase::Done);
    }
}

#[test]
fn modified_unsigned_wrong_attempt_and_malformed_replies_do_not_advance() {
    let signer = key();
    let (mut process, auth) = start(&signer);
    let body = response(&auth, "authorized");
    let signature = signer.sign(body.as_bytes());
    assert_eq!(
        process.callback(response(&auth, "declined").as_bytes(), &signature),
        Err(Error::Authentication)
    );
    for (from, to) in [
        ("order-1", "order-2"),
        ("attempt-1", "attempt-2"),
        ("1999", "2999"),
        ("USD", "EUR"),
    ] {
        assert_eq!(
            deliver(&mut process, &signer, &body.replace(from, to)),
            Err(Error::Correlation)
        );
    }
    for malformed in [
        body.replace("1999", "0"),
        body.replace("1999", "1999.0"),
        body.replace("1999", "1999,\"other\":true"),
        body.replace("1999", "1999,\"amount_minor\":1999"),
        body.replace("v1", "v2"),
        body.replace("authorized", "unknown"),
        format!("{body}\n"),
        "x".repeat(513),
    ] {
        assert_eq!(
            deliver(&mut process, &signer, &malformed),
            Err(Error::Contract)
        );
    }
    assert_eq!(process.state(), State::Pending);
    assert_eq!(process.phase(), Phase::Authorizing { deadline: 15 });
}

#[test]
fn invalid_terms_and_deadline_overflow_fail_closed() {
    let signer = key();
    for (order, attempt, currency, now, error) in [
        ("", "a", "EUR", 0, Error::Terms),
        ("o", "a.>", "EUR", 0, Error::Terms),
        ("o", "a", "eur", 0, Error::Terms),
        ("o", "a", "EUR", u64::MAX, Error::Clock),
    ] {
        let result = Process::start(
            order,
            attempt,
            NonZeroU64::MIN,
            currency,
            signer.verifying_key(),
            now,
            window(),
        );
        assert!(matches!(result, Err(reason) if reason == error));
    }
    let (mut process, auth) = start(&signer);
    deliver(&mut process, &signer, &response(&auth, "authorized")).unwrap();
    process.advance_to(u64::MAX).unwrap();
    assert_eq!(process.request_capture(window()).unwrap_err(), Error::Clock);
    assert_eq!(process.phase(), Phase::AwaitCapture);
}
