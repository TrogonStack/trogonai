use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use trogonai_harness_host::CancelToken;
use trogonai_harness_types::Credential;

use crate::credentials::{CatalogAuthority, CredentialError, SelectedCredential};
use crate::runtime::CredentialDirectory;
use crate::workers::{
    AuthWorkers, InventoryRefreshAction, InventoryRefreshDestination, PreparedCatalog, PreparedCatalogEntry,
    ProviderPreparationInput, ProviderPreparationIntent, detect_source_inventory,
};
use crate::{AuthRuntime, CatalogAccess};

use super::*;

struct BlockingCatalog {
    entered: Arc<AtomicBool>,
    release: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
}

impl BlockingCatalog {
    async fn fetch_picker_catalog(
        &self,
        _access: CatalogAccess<'_>,
        _endpoint: &str,
        cancel: &CancelToken,
    ) -> PreparedCatalog {
        self.entered.store(true, Ordering::Release);
        while !self.release.load(Ordering::Acquire) {
            if cancel.is_cancelled() {
                self.cancelled.store(true, Ordering::Release);
                return PreparedCatalog::Failed;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        PreparedCatalog::Catalog(vec![PreparedCatalogEntry {
            id: "test/prepared".to_owned(),
            model_type: "language".to_owned(),
        }])
    }
}

fn token(raw: &str) -> Credential {
    Credential::new(raw).expect("a non-empty credential")
}

fn run_provider_preparation_with_candidate(
    catalog: &BlockingCatalog,
    input: ProviderPreparationInput,
    cancel: &CancelToken,
) -> ProviderPreparationResult {
    futures_executor::block_on(async {
        let candidate = input.candidate.as_ref().expect("candidate");
        let access = CatalogAccess::Authenticated {
            source: candidate.source,
            credential: &candidate.token,
            team_context: candidate.gateway_team(),
            account_id: candidate.account_id(),
            authority: CatalogAuthority::Explicit,
        };
        let models_path = input.models_path.clone();
        let fetched = catalog.fetch_picker_catalog(access, &models_path, cancel).await;
        let ProviderPreparationInput {
            intent,
            models_path,
            preferred_source,
            primary_model,
            preferred_model,
            candidate,
        } = input;
        ProviderPreparationResult {
            credential: candidate,
            catalog: Some(fetched),
            input: ProviderPreparationInput {
                intent,
                models_path,
                preferred_source,
                primary_model,
                preferred_model,
                candidate: None,
            },
            cancelled: cancel.is_cancelled(),
        }
    })
}

#[test]
fn provider_preparation_transfers_inputs_and_result_once() {
    let catalog = BlockingCatalog {
        entered: Arc::new(AtomicBool::new(false)),
        release: Arc::new(AtomicBool::new(false)),
        cancelled: Arc::new(AtomicBool::new(false)),
    };
    let candidate = SelectedCredential::new(token("r-original01"), CredentialSource::StoredKey);
    let input = ProviderPreparationInput {
        intent: ProviderPreparationIntent::Provider {
            target: ProviderId::Gateway,
            allow_login: false,
            origin: ProviderSwitchIntent::Manual,
            fallback: None,
        },
        models_path: "/models".to_owned(),
        preferred_source: None,
        primary_model: None,
        preferred_model: Some("test/prepared".to_owned()),
        candidate: Some(candidate),
    };
    let mut workers = AuthWorkers::default();
    let entered = Arc::clone(&catalog.entered);
    let release = Arc::clone(&catalog.release);
    workers.begin_provider_preparation(&Tracer::default(), move |worker_cancel| {
        run_provider_preparation_with_candidate(
            &BlockingCatalog {
                entered,
                release,
                cancelled: Arc::new(AtomicBool::new(false)),
            },
            input,
            &worker_cancel,
        )
    });
    while !catalog.entered.load(Ordering::Acquire) {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(workers.take_provider_preparation().is_none());
    catalog.release.store(true, Ordering::Release);
    let prepared = loop {
        if let Some(result) = workers.take_provider_preparation() {
            break result;
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    assert_eq!(prepared.credential.expect("credential").token.expose(), "r-original01");
    assert_eq!(prepared.input.preferred_model.as_deref(), Some("test/prepared"));
    assert!(matches!(prepared.catalog, Some(PreparedCatalog::Catalog(_))));
    assert!(workers.take_provider_preparation().is_none());
}

#[test]
fn provider_preparation_cancellation_reaches_blocked_catalog_fetch() {
    let catalog = BlockingCatalog {
        entered: Arc::new(AtomicBool::new(false)),
        release: Arc::new(AtomicBool::new(false)),
        cancelled: Arc::new(AtomicBool::new(false)),
    };
    let input = ProviderPreparationInput {
        intent: ProviderPreparationIntent::Provider {
            target: ProviderId::Gateway,
            allow_login: false,
            origin: ProviderSwitchIntent::Manual,
            fallback: None,
        },
        models_path: "/models".to_owned(),
        preferred_source: None,
        primary_model: None,
        preferred_model: None,
        candidate: Some(SelectedCredential::new(token("key"), CredentialSource::StoredKey)),
    };
    let mut workers = AuthWorkers::default();
    let entered = Arc::clone(&catalog.entered);
    let cancelled = Arc::clone(&catalog.cancelled);
    workers.begin_provider_preparation(&Tracer::default(), move |worker_cancel| {
        run_provider_preparation_with_candidate(
            &BlockingCatalog {
                entered,
                release: Arc::new(AtomicBool::new(false)),
                cancelled,
            },
            input,
            &worker_cancel,
        )
    });
    while !catalog.entered.load(Ordering::Acquire) {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(workers.cancel_provider_preparation(&Tracer::default()));
    workers.stop_provider_preparation();
    assert!(catalog.cancelled.load(Ordering::Acquire));
    assert!(!workers.provider_preparation_pending());
}

#[derive(Debug)]
struct ProbeMachine {
    present: Vec<CredentialSource>,
    unavailable: Vec<CredentialSource>,
}

#[async_trait]
impl CredentialDirectory for ProbeMachine {
    async fn source_exists(&self, source: CredentialSource) -> bool {
        self.present.contains(&source)
    }

    async fn probe_source(&self, source: CredentialSource) -> SourceInventoryProbe {
        if self.unavailable.contains(&source) {
            SourceInventoryProbe::Unavailable
        } else if self.present.contains(&source) {
            SourceInventoryProbe::Present
        } else {
            SourceInventoryProbe::Absent
        }
    }

    async fn load_source(
        &self,
        _source: CredentialSource,
        _cancel: &CancelToken,
    ) -> Result<Option<SelectedCredential>, CredentialError> {
        Ok(None)
    }
}

#[test]
fn inventory_refresh_applies_detected_sources_once() {
    let mut runtime = AuthRuntime::new();
    let mut workers = AuthWorkers::default();
    let machine = ProbeMachine {
        present: vec![CredentialSource::StoredKey],
        unavailable: vec![CredentialSource::TrogonaiLogin],
    };
    let action = InventoryRefreshAction {
        provider: ProviderId::Gateway,
        destination: InventoryRefreshDestination::AuthPicker,
    };
    assert_eq!(
        workers.begin_source_inventory_refresh(action, &Tracer::default(), move |_cancel| {
            futures_executor::block_on(detect_source_inventory(&machine))
        }),
        InventoryRefreshStart::Started
    );
    let (action, inventory) = loop {
        if let Some(result) = workers.take_source_inventory_refresh() {
            break result;
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    runtime.apply_source_inventory(inventory.expect("inventory"));
    assert!(matches!(
        InventoryRefreshResult::Ready(action),
        InventoryRefreshResult::Ready(_)
    ));
    assert!(runtime.source_inventory().contains(CredentialSource::StoredKey));
    assert!(runtime.unavailable_sources().contains(CredentialSource::TrogonaiLogin));
}
