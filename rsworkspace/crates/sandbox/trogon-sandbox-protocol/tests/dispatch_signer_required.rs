//! A service must have a dispatch signing key unless the operator explicitly allows unsigned dispatch.

use std::collections::HashMap;
use std::error::Error;

use trogon_sandbox_protocol::{
    DispatchSigner, DispatchSignerConfigError, ENV_SIGNING_KEY, ENV_SIGNING_KEY_FILE, UnsignedDispatch,
};

type TestResult = Result<(), Box<dyn Error>>;

fn required(
    vars: &[(&str, &str)],
    unsigned: UnsignedDispatch,
) -> Result<Option<DispatchSigner>, DispatchSignerConfigError> {
    let env: HashMap<String, String> = vars
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    DispatchSigner::from_lookup_required(&|name| env.get(name).cloned(), unsigned)
}

#[test]
fn a_missing_key_is_refused_by_default() {
    assert!(matches!(
        required(&[], UnsignedDispatch::Refused),
        Err(DispatchSignerConfigError::KeyRequired)
    ));
    assert!(matches!(
        required(
            &[(ENV_SIGNING_KEY, ""), (ENV_SIGNING_KEY_FILE, "")],
            UnsignedDispatch::Refused
        ),
        Err(DispatchSignerConfigError::KeyRequired)
    ));
}

#[test]
fn the_explicit_opt_in_allows_a_missing_key() -> TestResult {
    assert!(required(&[], UnsignedDispatch::Allowed)?.is_none());
    Ok(())
}

#[test]
fn a_configured_key_is_used_whatever_the_opt_in() -> TestResult {
    let (seed, _) = DispatchSigner::generate_keypair_b64();
    assert!(required(&[(ENV_SIGNING_KEY, &seed)], UnsignedDispatch::Refused)?.is_some());
    assert!(required(&[(ENV_SIGNING_KEY, &seed)], UnsignedDispatch::Allowed)?.is_some());
    Ok(())
}

#[test]
fn a_bad_key_stays_an_error_even_when_unsigned_dispatch_is_allowed() {
    assert!(matches!(
        required(&[(ENV_SIGNING_KEY, "not a seed")], UnsignedDispatch::Allowed),
        Err(DispatchSignerConfigError::InvalidSeed)
    ));
}

#[test]
fn the_opt_in_flag_parses_into_the_enum() {
    assert_eq!(UnsignedDispatch::from(false), UnsignedDispatch::Refused);
    assert_eq!(UnsignedDispatch::from(true), UnsignedDispatch::Allowed);
}
