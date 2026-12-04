use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use trogonai_harness_types::Credential;

use super::{ApiKeyValidator, ApiKeyVerdict, NoApiKeyValidator};

/// A validator that knows one key and counts what it was asked.
#[derive(Default)]
struct Knows {
    asked: AtomicUsize,
}

#[async_trait]
impl ApiKeyValidator for Knows {
    async fn validate(&self, api_key: &Credential) -> ApiKeyVerdict {
        self.asked.fetch_add(1, Ordering::Relaxed);
        if api_key.expose() == "r-accepted01" {
            ApiKeyVerdict::Accepted
        } else {
            ApiKeyVerdict::Refused
        }
    }
}

fn key(value: &str) -> Credential {
    Credential::new(value).expect("a static key is not empty")
}

#[test]
fn every_key_goes_to_the_installed_validator() {
    let validator = Knows::default();

    assert_eq!(
        futures_executor::block_on(validator.validate(&key("r-accepted01"))),
        ApiKeyVerdict::Accepted
    );
    assert_eq!(
        futures_executor::block_on(validator.validate(&key("other-key"))),
        ApiKeyVerdict::Refused
    );
    assert_eq!(validator.asked.load(Ordering::Relaxed), 2);
}

#[test]
fn a_host_with_nobody_to_ask_says_so_rather_than_refusing() {
    assert_eq!(
        futures_executor::block_on(NoApiKeyValidator.validate(&key("any-key"))),
        ApiKeyVerdict::Unavailable
    );
}
