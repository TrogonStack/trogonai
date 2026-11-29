use super::ModelListSnapshot;
use trogonai_harness_auth::CatalogPublicOnlyReason;
use trogonai_harness_types::provider::ProviderId;
use trogonai_harness_types::{ModelId, OutputFormat};

use crate::model_catalog::{AccessLevel, AccessMetadata};

fn ids(names: &[&str]) -> Vec<ModelId> {
    names
        .iter()
        .map(|name| ModelId::new(*name).expect("a well-formed model id"))
        .collect()
}

const fn everything() -> AccessMetadata {
    AccessMetadata {
        level: AccessLevel::Authenticated,
        source: None,
        public_only_reason: None,
        private_models_may_be_hidden: false,
    }
}

const fn public_only(reason: CatalogPublicOnlyReason) -> AccessMetadata {
    AccessMetadata {
        level: AccessLevel::PublicOnly,
        source: None,
        public_only_reason: Some(reason),
        private_models_may_be_hidden: true,
    }
}

#[test]
fn catalog_details_keep_names_efforts_restrictions_and_limit_counts_aligned() {
    let catalog = crate::catalog_json::parse_catalog(r#"{"data":[
            {"id":"provider/fast", "name":"  Fast model  ", "reasoning_options":[{"type":"effort","values":["low","future-tier"]}], "pricing":{"fast":{}}},
            {"id":"provider/plain", "name":"   ", "reasoning_options":{}, "fast_options":42}
        ]}"#, crate::model_catalog::CatalogView::Full).unwrap();
    let ids = crate::model_catalog::model_ids(&catalog);
    let details: Vec<_> = catalog.iter().map(super::ModelDetail::from_catalog_entry).collect();
    let snapshot = ModelListSnapshot::new(&ids, public_only(CatalogPublicOnlyReason::NoCredential))
        .with_details(&details)
        .with_limit(1);
    let rendered: serde_json::Value = serde_json::from_str(&snapshot.render_json()).unwrap();
    assert_eq!(rendered["count"], 2);
    assert_eq!(rendered["shown_count"], 1);
    assert_eq!(rendered["more_count"], 1);
    assert_eq!(rendered["private_models_hidden"], true);
    assert_eq!(rendered["models"][0]["id"], rendered["ids"][0]);
    let unlimited: serde_json::Value = serde_json::from_str(
        &ModelListSnapshot::new(&ids, everything())
            .with_details(&details)
            .render_json(),
    )
    .unwrap();
    let fast = unlimited["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|model| model["id"] == "provider/fast")
        .unwrap();
    assert_eq!(fast["name"], "Fast model");
    assert_eq!(fast["efforts"], serde_json::json!(["low", "future-tier"]));
    assert_eq!(fast["fast"], true);
    let plain = unlimited["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|model| model["id"] == "provider/plain")
        .unwrap();
    assert!(plain.get("name").is_none());
    assert_eq!(plain["efforts"], serde_json::json!([]));
    assert_eq!(plain["fast"], false);
}

#[test]
fn model_details_never_offer_premium_on_subscription_routes_or_misaligned_ids() {
    let catalog = crate::catalog_json::parse_catalog(r#"{"data":[{"id":"openai/gpt-6-astra", "owned_by":"openai", "pricing":{"service_tiers":{"ultrafast":{"input":"1","output":"1"}}}}]}"#, crate::model_catalog::CatalogView::Full).unwrap();
    let ids = crate::model_catalog::model_ids(&catalog);
    let details = vec![super::ModelDetail::from_catalog_entry(&catalog[0])];
    for (provider, ultra) in [
        (ProviderId::Gateway, true),
        (ProviderId::Codex, false),
        (ProviderId::Grok, false),
    ] {
        let rendered: serde_json::Value = serde_json::from_str(
            &ModelListSnapshot::new(&ids, everything())
                .with_details(&details)
                .with_provider(provider)
                .render_json(),
        )
        .unwrap();
        assert_eq!(rendered["models"][0]["ultrafast"], ultra);
    }
    let mismatched = self::ids(&["different"]);
    let rendered: serde_json::Value = serde_json::from_str(
        &ModelListSnapshot::new(&mismatched, everything())
            .with_details(&details)
            .render_json(),
    )
    .unwrap();
    assert!(rendered.get("models").is_none());
}

#[test]
fn model_discovery_never_advertises_catalog_premium_on_an_unadmitted_gateway_model() {
    let catalog = crate::catalog_json::parse_catalog(r#"{"data":[{"id":"openai/unadmitted", "owned_by":"openai", "pricing":{"service_tiers":{"ultrafast":{"input":"1","output":"1"}}}}]}"#, crate::model_catalog::CatalogView::Full).unwrap();
    let ids = crate::model_catalog::model_ids(&catalog);
    let details = vec![super::ModelDetail::from_catalog_entry(&catalog[0])];
    let rendered: serde_json::Value = serde_json::from_str(
        &ModelListSnapshot::new(&ids, everything())
            .with_details(&details)
            .render_json(),
    )
    .unwrap();
    assert_eq!(rendered["models"][0]["ultrafast"], false);
}

#[test]
fn a_catalog_is_listed_in_the_order_it_was_sorted_into() {
    let ids = ids(&["alpha", "beta", "gamma"]);
    let snapshot = ModelListSnapshot::new(&ids, everything());

    assert_eq!(
        snapshot.render_text(),
        "[models] 3 available\n - alpha\n - beta\n - gamma\n"
    );
    assert_eq!(
        snapshot.render(OutputFormat::Json),
        r#"{"kind":"models","count":3,"shown_count":3,"more_count":0,"private_models_hidden":false,"ids":["alpha","beta","gamma"]}"#
    );
}

#[test]
fn a_limit_shortens_the_list_without_shortening_the_count() {
    let ids = ids(&["alpha", "beta", "gamma"]);
    let snapshot = ModelListSnapshot::new(&ids, everything()).with_limit(2);

    assert_eq!(
        snapshot.render_text(),
        "[models] 3 available\n - alpha\n - beta\n ... and 1 more\n",
        "the count says three so that the person can tell the list is cut"
    );
    assert_eq!(
        snapshot.render_json(),
        r#"{"kind":"models","count":3,"shown_count":2,"more_count":1,"private_models_hidden":false,"ids":["alpha","beta"]}"#
    );
}

#[test]
fn a_limit_wider_than_the_catalog_hides_nothing_and_says_so() {
    let ids = ids(&["alpha"]);
    let snapshot = ModelListSnapshot::new(&ids, everything()).with_limit(9);

    assert_eq!(snapshot.render_text(), "[models] 1 available\n - alpha\n");
    assert_eq!(
        snapshot.render_json(),
        r#"{"kind":"models","count":1,"shown_count":1,"more_count":0,"private_models_hidden":false,"ids":["alpha"]}"#
    );
}

#[test]
fn a_gateway_that_returned_nothing_says_that_rather_than_printing_a_heading() {
    let snapshot = ModelListSnapshot::new(&[], everything());

    assert_eq!(
        snapshot.render(OutputFormat::Text),
        "[models] no models returned by gateway\n"
    );
    assert_eq!(snapshot.render_interactive_body(), "no models returned by gateway");
    assert_eq!(
        snapshot.render_json(),
        r#"{"kind":"models","count":0,"shown_count":0,"more_count":0,"private_models_hidden":false,"ids":[]}"#
    );
}

#[test]
fn a_subscription_route_that_returned_nothing_names_itself() {
    let snapshot = ModelListSnapshot::new(&[], everything()).with_provider(ProviderId::Codex);

    assert_eq!(
        snapshot.render_text(),
        "[models] no models returned by Codex subscription\n"
    );
    assert_eq!(
        snapshot.render_interactive_body(),
        "no models returned by Codex subscription"
    );
}

#[test]
fn a_subscription_catalog_lists_each_model_with_its_route() {
    let ids = ids(&["alpha", "beta"]);
    let snapshot = ModelListSnapshot::new(&ids, everything()).with_provider(ProviderId::Codex);

    assert_eq!(
        snapshot.render_text(),
        "[models] 2 available\n - alpha · Codex subscription\n - beta · Codex subscription\n"
    );
    assert_eq!(
        snapshot.render_json(),
        r#"{"kind":"models","count":2,"shown_count":2,"more_count":0,"private_models_hidden":false,"ids":["alpha","beta"],"models":[{"id":"alpha","source":"Codex subscription"},{"id":"beta","source":"Codex subscription"}]}"#
    );
}

#[test]
fn a_short_list_says_why_it_is_short_and_what_to_do_about_it() {
    let ids = ids(&["alpha"]);
    let cases = [
        (
            CatalogPublicOnlyReason::NoCredential,
            "Using the public model catalog; sign in with Vercel or use an AI Gateway API key for team-private models.",
        ),
        (
            CatalogPublicOnlyReason::TrogonaiLoginTeamRequired,
            "Choose a Vercel team to load its private models.",
        ),
        (
            CatalogPublicOnlyReason::TrogonaiLoginRefreshRequired,
            "Vercel sign-in must refresh before team-private models can load.",
        ),
        (
            CatalogPublicOnlyReason::CredentialRefreshFailed,
            "Vercel sign-in refresh failed; using the public model catalog.",
        ),
        (
            CatalogPublicOnlyReason::AuthenticatedCredentialRejected,
            "Your Gateway credential was rejected; using the public model catalog.",
        ),
    ];

    for (reason, explanation) in cases {
        let snapshot = ModelListSnapshot::new(&ids, public_only(reason));
        assert_eq!(
            snapshot.render_text(),
            format!("[models] 1 available\n - alpha\n[models] {explanation}\n")
        );
        assert_eq!(
            snapshot.render_interactive_body(),
            format!("1 available\n - alpha\n{explanation}")
        );
    }
}

#[test]
fn an_empty_catalog_that_was_asked_for_as_nobody_still_explains_itself() {
    let snapshot = ModelListSnapshot::new(
        &[],
        public_only(CatalogPublicOnlyReason::AuthenticatedCredentialRejected),
    );

    assert_eq!(
        snapshot.render_text(),
        "[models] no models returned by gateway\n[models] Your Gateway credential was rejected; using the public model catalog.\n",
        "nothing returned and nothing explained reads as a gateway with no models"
    );
    assert_eq!(
        snapshot.render_interactive_body(),
        "no models returned by gateway\nYour Gateway credential was rejected; using the public model catalog."
    );
}

#[test]
fn a_credential_that_hid_nothing_is_not_mentioned_at_all() {
    let ids = ids(&["alpha"]);
    let snapshot = ModelListSnapshot::new(&ids, everything());

    assert!(!snapshot.render_text().contains("team-private"));
    assert!(!snapshot.render_interactive_body().contains("team-private"));
}

#[test]
fn a_catalog_known_to_be_short_for_no_stated_reason_still_admits_it() {
    let ids = ids(&["alpha"]);
    let access = AccessMetadata {
        level: AccessLevel::PublicOnly,
        source: None,
        public_only_reason: None,
        private_models_may_be_hidden: true,
    };
    let snapshot = ModelListSnapshot::new(&ids, access);

    assert_eq!(
        snapshot.render_text(),
        "[models] 1 available\n - alpha\n[models] Using the public model catalog.\n"
    );
    assert!(snapshot.render_json().contains(r#""private_models_hidden":true"#));
}
