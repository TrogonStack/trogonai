//! Minimal proof that a Preview 3 async import can back an existing trogonai trait.

use async_trait::async_trait;
use trogonai_harness_host::secrets::{LaunchOutcome, UrlOpener};

#[allow(unsafe_code)]
mod bindings;

#[derive(Debug, Clone, Copy, Default)]
struct WasiP3UrlOpener;

#[async_trait]
impl UrlOpener for WasiP3UrlOpener {
    async fn launch(&self, target: &str) -> LaunchOutcome {
        if bindings::trogonai::wasip3_proof::host::launch(target.to_owned()).await {
            LaunchOutcome::Opened
        } else {
            LaunchOutcome::NotLaunched
        }
    }
}

impl bindings::Guest for bindings::Component {
    async fn probe(target: String) -> bool {
        WasiP3UrlOpener.open(&target).await
    }
}
