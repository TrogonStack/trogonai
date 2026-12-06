use std::sync::Mutex;

use futures_executor::block_on;

use trogonai_harness_types::{GatewayTimestamp, GenerationCost, GenerationRecord, GenerationTokens, ModelId};

use super::*;

fn record(generation: &GenerationId) -> GenerationRecord {
    GenerationRecord {
        id: generation.clone(),
        created_at: GatewayTimestamp::parse("1970-01-01T00:00:01Z").expect("epoch"),
        model: ModelId::new("rust/provider-model").expect("non-empty"),
        cost: GenerationCost::new(1.0).expect("not negative"),
        tokens: GenerationTokens::new(2, 3, 0, 0, None).expect("counts"),
        billable_web_search_calls: 0,
    }
}

#[derive(Default)]
struct Recording {
    seen: Mutex<Vec<String>>,
}

#[async_trait]
impl GenerationUsageProvider for Recording {
    async fn lookup(&self, request: LookupRequest<'_>) -> Result<LookupOutcome, LookupError> {
        self.seen
            .lock()
            .expect("uncontended")
            .push(request.generation.as_str().to_owned());
        Ok(LookupOutcome::Found(Box::new(record(request.generation))))
    }
}

fn a_generation() -> GenerationId {
    GenerationId::parse("gen_01ARZ3NDEKTSV4RRFFQ69G5FAV").expect("well-formed")
}

#[test]
fn a_lookup_reaches_the_provider_the_caller_installed() {
    let credential = Credential::new("credential").expect("non-empty");
    let generation = a_generation();
    let provider = Recording::default();

    let outcome = block_on(provider.lookup(LookupRequest {
        credential: &credential,
        team: None,
        origin: "https://provider.example",
        generation: &generation,
    }))
    .expect("the fake answers");

    assert_eq!(
        provider.seen.lock().expect("uncontended").as_slice(),
        [generation.as_str().to_owned()]
    );
    let LookupOutcome::Found(found) = outcome else {
        panic!("the fake reports a record");
    };
    assert_eq!(found.model.as_str(), "rust/provider-model");
}

#[test]
fn a_host_with_no_transport_says_so_rather_than_writing_the_generation_off() {
    let credential = Credential::new("credential").expect("non-empty");
    let generation = a_generation();

    let error = block_on(NoGenerationUsage.lookup(LookupRequest {
        credential: &credential,
        team: None,
        origin: "https://provider.example",
        generation: &generation,
    }))
    .expect_err("nothing is wired up");

    assert_eq!(error, LookupError::Unavailable);
}

#[test]
fn a_generation_is_asked_about_only_by_the_route_that_billed_it() {
    let routes = GenerationUsageRoutes::gateway_only(Arc::new(NoGenerationUsage));

    assert!(routes.select(ProviderId::Gateway).is_some());
    assert!(routes.select(ProviderId::Codex).is_none());
    assert!(routes.select(ProviderId::Grok).is_none());
    assert!(GenerationUsageRoutes::default().select(ProviderId::Gateway).is_none());
}

#[test]
fn route_wiring_is_all_a_debug_line_says_about_the_providers() {
    let shown = format!("{:?}", GenerationUsageRoutes::gateway_only(Arc::new(NoGenerationUsage)));

    assert_eq!(
        shown,
        "GenerationUsageRoutes { gateway: true, codex: false, grok: false }"
    );
}

#[test]
fn a_request_never_carries_the_credential_into_a_log_line() {
    let credential = Credential::new("sk-live-secret").expect("non-empty");
    let generation = a_generation();
    let team = TeamName::new("team_abc123").expect("printable");

    let shown = format!(
        "{:?}",
        LookupRequest {
            credential: &credential,
            team: Some(&team),
            origin: "https://provider.example",
            generation: &generation,
        }
    );

    assert!(!shown.contains("sk-live-secret"), "{shown}");
    assert!(shown.contains("team_abc123"), "{shown}");
}
