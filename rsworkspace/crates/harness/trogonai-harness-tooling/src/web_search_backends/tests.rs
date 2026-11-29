use serde_json::json;

use super::*;

use crate::web_search_contract::RequestedFilters;

fn input(backend: SearchBackendId) -> ProviderToolInput {
    ProviderToolInput {
        backend,
        allowed_domains: Vec::new(),
        blocked_domains: Vec::new(),
        max_results: 5,
        max_output_tokens: 4096,
        max_output_chars: 8000,
    }
}

fn asked(input: &ProviderToolInput) -> Value {
    serde_json::from_str(&provider_tools_json(input).expect("a described search")).expect("json")
}

#[test]
fn every_backend_trogonai_offers_can_do_everything_a_search_needs_doing() {
    for policy in default_backend_policies() {
        assert!(
            policy.can_satisfy(RequestedFilters {
                allowed_domains: true,
                blocked_domains: true,
            }),
            "{} is offered and cannot be asked",
            policy.id.as_str()
        );
    }
}

#[test]
fn the_default_policy_tries_the_backends_it_describes() {
    let policy = default_policy();

    assert_eq!(policy.preferred_backends, default_backend_order());
    assert_eq!(policy.backend_policies.len(), 3);
    assert_eq!(
        policy
            .backend_policies
            .iter()
            .map(|entry| entry.id.clone())
            .collect::<Vec<_>>(),
        vec![exa_search(), perplexity_search(), parallel_search()]
    );
}

#[test]
fn nothing_pinned_leaves_the_default_order_alone() {
    assert_eq!(preferred_backends_override(None), Ok(None));
    assert_eq!(preferred_backends_override(Some("")), Ok(None));
    assert_eq!(selected_backend(None), Ok(exa_search()));
}

#[test]
fn a_pinned_backend_is_the_only_one_tried() {
    assert_eq!(
        preferred_backends_override(Some(EXA_SEARCH)),
        Ok(Some(vec![exa_search()]))
    );
    assert_eq!(
        preferred_backends_override(Some(PARALLEL_SEARCH)),
        Ok(Some(vec![parallel_search()]))
    );
    assert_eq!(selected_backend(Some(PARALLEL_SEARCH)), Ok(parallel_search()));
    assert_eq!(selected_backend(Some(EXA_SEARCH)), Ok(exa_search()));
}

#[test]
fn pinning_a_backend_trogonai_does_not_offer_is_refused_rather_than_ignored() {
    assert_eq!(
        preferred_backends_override(Some("bing")),
        Err(UnknownSearchBackendError("bing".to_owned()))
    );
    assert_eq!(
        selected_backend(Some("bing")),
        Err(UnknownSearchBackendError("bing".to_owned()))
    );
    assert_eq!(
        selected_tool_name(&SearchBackendId::new("bing")),
        Err(UnknownSearchBackendError("bing".to_owned()))
    );
}

#[test]
fn each_backend_is_reached_through_the_tool_the_gateway_calls_it() {
    assert_eq!(selected_tool_name(&exa_search()), Ok("exa_search"));
    assert_eq!(selected_tool_name(&perplexity_search()), Ok("perplexity_search"));
    assert_eq!(selected_tool_name(&parallel_search()), Ok("parallel_search"));
}

#[test]
fn an_exa_search_asks_for_concise_highlights_and_may_confine_or_keep_out_of_domains() {
    let tools = asked(&input(exa_search()));

    assert_eq!(tools[0]["id"], "gateway.exa_search");
    assert_eq!(tools[0]["name"], "exa_search");
    assert_eq!(tools[0]["args"]["numResults"], 5);
    assert_eq!(tools[0]["args"]["contents"]["highlights"], true);
    assert_eq!(tools[0]["args"].get("includeDomains"), None);
    assert_eq!(tools[0]["args"].get("excludeDomains"), None);

    let mut confined = input(exa_search());
    confined.allowed_domains = vec!["docs.rs".to_owned()];
    assert_eq!(asked(&confined)[0]["args"]["includeDomains"], json!(["docs.rs"]));

    let mut kept_out = input(exa_search());
    kept_out.blocked_domains = vec!["example.com".to_owned()];
    assert_eq!(asked(&kept_out)[0]["args"]["excludeDomains"], json!(["example.com"]));
}

#[test]
fn a_perplexity_search_asks_for_a_bounded_number_of_results_and_tokens() {
    let asked = asked(&input(perplexity_search()));

    assert_eq!(asked[0]["id"], "gateway.perplexity_search");
    assert_eq!(asked[0]["name"], "perplexity_search");
    assert_eq!(asked[0]["args"]["maxResults"], 5);
    assert_eq!(asked[0]["args"]["maxTokens"], 4096);
    assert_eq!(asked[0]["args"].get("searchDomainFilter"), None);
}

#[test]
fn a_parallel_search_asks_in_one_shot_and_bounds_what_it_quotes() {
    let asked = asked(&input(parallel_search()));

    assert_eq!(asked[0]["id"], "gateway.parallel_search");
    assert_eq!(asked[0]["args"]["mode"], "one-shot");
    assert_eq!(asked[0]["args"]["excerpts"]["maxCharsTotal"], 8000);
    assert_eq!(asked[0]["args"].get("sourcePolicy"), None);
}

#[test]
fn perplexity_is_told_to_keep_out_of_a_domain_by_being_given_it_negated() {
    let mut confined = input(perplexity_search());
    confined.allowed_domains = vec!["docs.rs".to_owned()];
    assert_eq!(asked(&confined)[0]["args"]["searchDomainFilter"], json!(["docs.rs"]));

    let mut kept_out = input(perplexity_search());
    kept_out.blocked_domains = vec!["spam.example".to_owned()];
    assert_eq!(
        asked(&kept_out)[0]["args"]["searchDomainFilter"],
        json!(["-spam.example"])
    );
}

#[test]
fn parallel_is_told_which_list_it_was_given() {
    let mut confined = input(parallel_search());
    confined.allowed_domains = vec!["docs.rs".to_owned()];
    assert_eq!(
        asked(&confined)[0]["args"]["sourcePolicy"],
        json!({ "includeDomains": ["docs.rs"] })
    );

    let mut kept_out = input(parallel_search());
    kept_out.blocked_domains = vec!["spam.example".to_owned()];
    assert_eq!(
        asked(&kept_out)[0]["args"]["sourcePolicy"],
        json!({ "excludeDomains": ["spam.example"] })
    );
}

#[test]
fn a_search_cannot_be_confined_and_kept_out_at_the_same_time() {
    let mut contradictory = input(perplexity_search());
    contradictory.allowed_domains = vec!["docs.rs".to_owned()];
    contradictory.blocked_domains = vec!["spam.example".to_owned()];

    assert_eq!(
        provider_tools_json(&contradictory),
        Err(ProviderToolError::Conflicting(ConflictingDomainFiltersError))
    );
}

#[test]
fn a_backend_trogonai_does_not_offer_cannot_be_described_a_search() {
    assert_eq!(
        provider_tools_json(&input(SearchBackendId::new("bing"))),
        Err(ProviderToolError::Unknown(UnknownSearchBackendError("bing".to_owned())))
    );
}

#[test]
fn the_shipped_search_advertises_itself_without_the_brackets_around_it() {
    let advertisement = web_search_gateway_advertisement(None).expect("the default backend is one trogonai offers");

    assert!(!advertisement.starts_with('['));
    assert!(!advertisement.ends_with(']'));
    let spliced: Vec<Value> =
        serde_json::from_str(&format!("[{advertisement}]")).expect("the span splices back into an array");
    assert_eq!(spliced.len(), 1);
}

#[test]
fn a_backend_nobody_offers_is_not_advertised() {
    assert!(matches!(
        web_search_gateway_advertisement(Some("bing")),
        Err(ProviderToolError::Unknown(_))
    ));
}
