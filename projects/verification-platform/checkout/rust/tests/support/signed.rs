use std::num::NonZeroU64;

use checkout_verification::{
    Event,
    provider::{Process, Request},
};
use ed25519_dalek::{Signer, SigningKey};

use super::{ORDER, Result};

fn reply(process: &mut Process, key: &SigningKey, request: &Request) -> Result<Event> {
    let operation = &serde_json::to_value(request)?["operation"];
    let result = match operation.as_str() {
        Some("checkout.authorize.v1") => "checkout.authorized.v1",
        Some("checkout.capture.v1") => "checkout.captured.v1",
        _ => return Err("unsupported payment operation".into()),
    };
    let id = request.request_id();
    let body = format!(
        r#"{{"result":"{result}","request_id":"{id}","payment":{{"order":"{ORDER}","attempt":"attempt-1","amount_minor":1999,"currency":"USD"}},"provider_reference":"provider-{id}"}}"#
    );
    let body = body.as_bytes();
    let signature = key.sign(body);
    Ok(process.callback(body, &signature)?)
}

pub fn signed_attempt() -> Result<[Event; 4]> {
    let mut seed = [0; 32];
    getrandom::fill(&mut seed).expect("fresh signing material");
    let key = SigningKey::from_bytes(&seed);
    let window = NonZeroU64::new(5).unwrap();
    let (mut process, requested, authorization) = Process::start(
        ORDER,
        "attempt-1",
        NonZeroU64::new(1999).unwrap(),
        "USD",
        key.verifying_key(),
        10,
        window,
    )?;
    let timed_out = process.advance_to(15)?.ok_or("missing timeout")?;
    let authorized = reply(&mut process, &key, &authorization)?;
    let capture = process.request_capture(window)?;
    let captured = reply(&mut process, &key, &capture)?;
    Ok([requested, timed_out, authorized, captured])
}
