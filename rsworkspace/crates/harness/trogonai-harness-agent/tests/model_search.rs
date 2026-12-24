//! Public model picker and completion acceptance for abbreviated model names.

#![allow(clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use trogonai_harness_agent::model_cache_runtime::{
    ModelCacheRuntime, ModelCatalogSource, ModelMenu, ModelMenuItem, ModelMenuLoadState, ModelProviderFilter,
};
use trogonai_harness_auth::{CatalogAccess, CatalogPublicOnly};
use trogonai_harness_gateway::{Capabilities, CatalogEntry, CatalogFailure, CatalogRequest};
use trogonai_harness_host::{CancelToken, memory::FixedClock};
use trogonai_harness_types::{MenuStep, ModelId, service_tier::PremiumLatencyCapability};

fn model(id: &str) -> ModelId {
    ModelId::new(id).expect("model id")
}

fn menu(ids: &[&str]) -> ModelMenu {
    let mut menu = ModelMenu::default();
    menu.active = true;
    menu.load_state = ModelMenuLoadState::Ready;
    menu.items = ids
        .iter()
        .map(|id| ModelMenuItem {
            id: model(id),
            capabilities: Capabilities::for_model(id),
        })
        .collect();
    menu
}

fn visible(menu: &ModelMenu) -> Vec<&str> {
    (0..menu.filtered_item_count())
        .map(|index| menu.item_at(index).expect("visible row").id.as_str())
        .collect()
}

#[test]
fn model_queries_admit_words_and_anchored_abbreviations() {
    let mut menu = menu(&["anthropic/claude-sonnet-4.5"]);
    for query in [
        "",
        " \t",
        " Claude-Sonnet ",
        "ANTHROPIC/claude",
        "claude sonnet 4.5",
        "anthropic sonnet",
        "Sonnet45",
        "sonnet 4-5",
        "anthropic / sonnet",
        "cs45",
        "anthropic sonet",
    ] {
        menu.set_query(query);
        assert_eq!(visible(&menu), ["anthropic/claude-sonnet-4.5"], "{query:?}");
    }
    for query in ["opus", "sonnet opus", "nthrpc", "- /"] {
        menu.set_query(query);
        assert!(visible(&menu).is_empty(), "{query:?}");
    }
    menu.items = vec![ModelMenuItem {
        id: model("acme/gpt4omni"),
        capabilities: Capabilities::for_model("acme/gpt4omni"),
    }];
    menu.set_query("omi");
    assert_eq!(visible(&menu), ["acme/gpt4omni"]);
    menu.set_query("mi");
    assert!(visible(&menu).is_empty());
}

#[test]
fn the_model_menu_ranks_matches_stably_and_respects_provider_tabs() {
    let ids = [
        "openai/gpt-4.5-preview",
        "openai/gpt-5",
        "anthropic/claude-opus-4.8",
        "acme/gpt5-lite",
        "acme/gpt5-pro",
        "openai/gpt-5-mini",
    ];
    let mut menu = menu(&ids);
    menu.set_query("gpt5");
    assert_eq!(
        visible(&menu),
        [
            "acme/gpt5-lite",
            "acme/gpt5-pro",
            "openai/gpt-5",
            "openai/gpt-5-mini",
            "openai/gpt-4.5-preview",
        ]
    );
    assert!(menu.item_at(5).is_none());
    assert!(menu.move_provider(MenuStep::Next));
    assert_eq!(menu.provider_filter(), ModelProviderFilter::Anthropic);
    assert!(visible(&menu).is_empty());
    assert!(menu.move_provider(MenuStep::Next));
    assert_eq!(menu.provider_filter(), ModelProviderFilter::OpenAi);
    assert_eq!(
        visible(&menu),
        ["openai/gpt-5", "openai/gpt-5-mini", "openai/gpt-4.5-preview"]
    );
    menu.set_query("");
    assert_eq!(
        visible(&menu),
        ["openai/gpt-4.5-preview", "openai/gpt-5", "openai/gpt-5-mini"]
    );
    assert_eq!(menu.items.iter().map(|item| item.id.as_str()).collect::<Vec<_>>(), ids);
}

struct Catalog(Vec<CatalogEntry>);

impl Catalog {
    fn new(ids: &[&str]) -> Self {
        Self(
            ids.iter()
                .map(|id| CatalogEntry {
                    name: None,
                    id: model(id),
                    model_type: "language".to_owned(),
                    released: 0,
                    has_tool_use: false,
                    has_reasoning: false,
                    reasoning_efforts: Vec::new(),
                    supports_fast_mode: false,
                    premium_latency: PremiumLatencyCapability::Unknown,
                    has_vision: false,
                    has_file_input: false,
                    has_web_search: false,
                    has_explicit_caching: false,
                    has_implicit_caching: false,
                    context_window: 0,
                    max_tokens: 0,
                    web_search_price: None,
                })
                .collect(),
        )
    }
}

impl ModelCatalogSource for Catalog {
    fn fetch(&self, _: &CatalogRequest<'_>, _: &CancelToken) -> Result<Vec<CatalogEntry>, CatalogFailure> {
        Ok(self.0.clone())
    }

    fn refresh_interval(&self) -> Option<Duration> {
        Some(Duration::ZERO)
    }
}

fn access() -> CatalogAccess<'static> {
    CatalogAccess::PublicOnly(CatalogPublicOnly::NoCredential)
}

#[test]
fn cached_completions_use_the_menu_order_before_applying_the_limit() {
    let ids = [
        "openai/gpt-4.5-preview",
        "openai/gpt-5",
        "anthropic/claude-opus-4.8",
        "acme/gpt5-lite",
        "acme/gpt5-pro",
    ];
    let mut cache = ModelCacheRuntime::new("/v1/models", Arc::new(FixedClock::new()));
    cache.load_cooperative(&Catalog::new(&ids), access());
    cache.open_menu();
    cache.set_menu_query("gpt5");
    let expected = [
        "acme/gpt5-lite",
        "acme/gpt5-pro",
        "openai/gpt-5",
        "openai/gpt-4.5-preview",
    ];
    assert_eq!(visible(&cache.menu), expected);
    for limit in [0, 1, 2, 3, 4, 8] {
        assert_eq!(
            cache.model_completions("gpt5", limit),
            expected.iter().take(limit).map(|id| model(id)).collect::<Vec<_>>()
        );
    }
    assert_eq!(
        cache.model_completions("anthropic opus", 8),
        [model("anthropic/claude-opus-4.8")]
    );
    assert_eq!(cache.model_completions(" \t", 8), ids.map(model));
    assert!(cache.model_completions("gpt5 absent", 8).is_empty());
}

#[test]
fn catalog_refresh_keeps_the_selected_model_when_better_matches_arrive() {
    let ids = ["openai/gpt-4.5-preview", "openai/gpt-5", "acme/gpt5-lite"];
    let mut cache = ModelCacheRuntime::new("/v1/models", Arc::new(FixedClock::new()));
    cache.load_cooperative(&Catalog::new(&ids), access());
    cache.open_menu();
    assert!(cache.poll_load_transition());
    cache.set_menu_query("gpt5");
    assert!(cache.menu.move_visible_items(MenuStep::Next, 3));
    assert_eq!(cache.menu.selected_model(), Some(model("openai/gpt-5")));
    assert_eq!(cache.menu.selected_index, 1);

    cache.load_cooperative(&Catalog::new(&["acme/gpt5-pro", ids[0], ids[1], ids[2]]), access());
    assert!(cache.poll_load_transition());

    assert_eq!(cache.menu.selected_model(), Some(model("openai/gpt-5")));
    assert_eq!(cache.menu.selected_index, 2);
    assert_eq!(
        visible(&cache.menu),
        [
            "acme/gpt5-pro",
            "acme/gpt5-lite",
            "openai/gpt-5",
            "openai/gpt-4.5-preview"
        ]
    );
}
