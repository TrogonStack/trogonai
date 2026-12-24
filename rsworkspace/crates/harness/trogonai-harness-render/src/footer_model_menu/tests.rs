use std::num::NonZeroU32;

use trogonai_harness_gateway::{GatewayMetadata, ModelFeatures};
use trogonai_harness_types::ModelId;

use super::*;
use crate::footer_render_input::{ModelMenuSource, model_menu_projection};

fn item(id: &str, capabilities: Capabilities) -> ModelMenuItem {
    ModelMenuItem {
        id: ModelId::new(id).expect("valid model id"),
        capabilities,
    }
}

fn capabilities(context: Option<u32>, output: Option<u32>, fast: bool) -> Capabilities {
    let metadata = GatewayMetadata {
        features: ModelFeatures {
            fast_mode: fast,
            ..ModelFeatures::default()
        },
        context_window: context.and_then(NonZeroU32::new),
        max_output_tokens: output.and_then(NonZeroU32::new),
        ..GatewayMetadata::default()
    };
    Capabilities::resolve("rust/test1", Some(&metadata))
}

fn projection<'a>(
    load_state: ModelMenuLoadState,
    catalog_state: ModelMenuCatalogState,
    items: &'a [ModelMenuItem],
    provider_index: usize,
) -> ModelMenuProjection<'a> {
    model_menu_projection(ModelMenuSource {
        active: true,
        load_state,
        catalog_state,
        items,
        provider_index,
        selected_index: 0,
        window_start: 0,
        query: "",
        options: None,
    })
}

fn options_projection<'a>(
    items: &'a [ModelMenuItem],
    options: ModelMenuOptionsProjection<'a>,
) -> ModelMenuProjection<'a> {
    model_menu_projection(ModelMenuSource {
        active: true,
        load_state: ModelMenuLoadState::Ready,
        items,
        query: "x",
        options: Some(options),
        ..ModelMenuSource::default()
    })
}

#[test]
fn a_picked_model_shows_its_effort_question_in_place_of_the_catalog() {
    let theme = RenderTheme::default();
    let model = ModelId::new("vendor/staged").expect("valid model id");
    let items = [item("vendor/staged", Capabilities::default())];
    let labels = ["default", "high", "xhigh"];
    let projection = options_projection(
        &items,
        ModelMenuOptionsProjection {
            model: &model,
            stage: ModelPickerStage::Effort,
            labels: &labels,
            selected_index: 1,
            current: None,
        },
    );

    let rows = menu_row_count(projection, 20);
    assert_eq!(rows, 5);
    let header = compose_model_menu_row(&theme, projection, 0, 80, rows);
    assert!(header.contains("Effort"));
    assert!(header.contains("vendor/staged"));
    assert!(!header.contains("Models"));
    let selected = format!("{}high", theme.selected_completion_style);
    assert!(compose_model_menu_row(&theme, projection, 3, 80, rows).contains(&selected));
    assert!(!compose_model_menu_row(&theme, projection, 2, 80, rows).contains(&selected));
    assert!(compose_model_menu_row(&theme, projection, 4, 80, rows).contains("xhigh"));
}

#[test]
fn a_speed_question_with_nothing_matching_says_so() {
    let theme = RenderTheme::default();
    let model = ModelId::new("vendor/staged").expect("valid model id");
    let items = [item("vendor/staged", Capabilities::default())];
    let projection = options_projection(
        &items,
        ModelMenuOptionsProjection {
            model: &model,
            stage: ModelPickerStage::Fast,
            labels: &[],
            selected_index: 0,
            current: None,
        },
    );

    let rows = menu_row_count(projection, 20);
    assert_eq!(rows, 3);
    assert!(compose_model_menu_row(&theme, projection, 0, 80, rows).contains("Fast mode"));
    assert!(compose_model_menu_row(&theme, projection, 2, 80, rows).contains("no matching mode"));
}

#[test]
fn renders_provider_tabs_and_compact_model_facts() {
    let theme = RenderTheme::default();
    let items = [
        item(
            "anthropic/claude-opus-4.8",
            capabilities(Some(1_000_000), Some(128_000), true),
        ),
        item("openai/gpt-5", Capabilities::default()),
    ];
    let projection = projection(ModelMenuLoadState::Ready, ModelMenuCatalogState::default(), &items, 0);
    let rows = menu_row_count(projection, 20);
    assert_eq!(rows, 4);

    let header = compose_model_menu_row(&theme, projection, 0, 120, rows);
    assert!(header.contains("Models 2"));
    assert!(header.contains("[All]"));
    assert!(header.contains("Anthropic"));

    let title = compose_model_menu_row(&theme, projection, 2, 120, rows);
    assert!(title.contains("anthropic/claude-opus-4.8"));
    assert!(title.contains("1M context · 128K output · Fast mode"));
    for omitted in [
        "●",
        "○",
        "Anthropic",
        "Current",
        "Reasoning",
        "Vision",
        "Tools",
        "Files",
        "Web",
    ] {
        assert!(!title.contains(omitted));
    }
}

#[test]
fn keeps_active_provider_visible_and_omits_unknown_metadata() {
    let theme = RenderTheme::default();
    let items = [
        item(
            "private-team-provider/model-with-a-very-long-name",
            Capabilities::default(),
        ),
        item("openai/gpt", Capabilities::default()),
        item("xai/grok", Capabilities::default()),
    ];
    let projection = projection(ModelMenuLoadState::Ready, ModelMenuCatalogState::default(), &items, 5);
    let rows = menu_row_count(projection, 5);
    let header = compose_model_menu_row(&theme, projection, 0, 42, rows);
    assert!(header.contains("[Others]"));
    assert!(visible_width_ignoring_ansi(&header) <= 42);

    let title = compose_model_menu_row(&theme, projection, 2, 24, rows);
    assert!(!title.contains("unknown"));
    assert!(visible_width_ignoring_ansi(&title) <= 24);
}

#[test]
fn keeps_shared_prefix_model_ids_distinguishable_when_narrow() {
    let theme = RenderTheme::default();
    let alpha = item(
        "provider/very-long-shared-family-production-reasoning-alpha",
        Capabilities::default(),
    );
    let beta = item(
        "provider/very-long-shared-family-production-reasoning-beta",
        Capabilities::default(),
    );

    let alpha_row = compose_title_row(&theme, &alpha, true, None, 40);
    assert!(alpha_row.contains("provider/very-lo"));
    assert!(alpha_row.contains("reasoning-alpha"));
    assert!(visible_width_ignoring_ansi(&alpha_row) <= 40);

    let beta_row = compose_title_row(&theme, &beta, false, None, 40);
    assert!(beta_row.contains("provider/very-lo"));
    assert!(beta_row.contains("reasoning-beta"));
    assert!(visible_width_ignoring_ansi(&beta_row) <= 40);
}

#[test]
fn states_and_navigation_budget_stay_bounded() {
    let theme = RenderTheme::default();
    let loading = projection(ModelMenuLoadState::Loading, ModelMenuCatalogState::default(), &[], 0);
    let rows = menu_row_count(loading, 10);
    assert_eq!(rows, 3);
    assert!(compose_model_menu_row(&theme, loading, 2, 80, rows).contains("Loading models…"));

    let empty = projection(ModelMenuLoadState::Ready, ModelMenuCatalogState::default(), &[], 0);
    assert!(compose_model_menu_row(&theme, empty, 2, 80, menu_row_count(empty, 10)).contains("No models available."));

    let failed = projection(
        ModelMenuLoadState::Failed,
        ModelMenuCatalogState {
            failure: Some(ModelMenuFailure {
                category: FailureCategory::Transport,
                retryable: true,
            }),
            ..ModelMenuCatalogState::default()
        },
        &[],
        0,
    );
    assert!(
        compose_model_menu_row(&theme, failed, 2, 80, menu_row_count(failed, 10))
            .contains("Could not reach AI Gateway; trogonai retries automatically.")
    );

    let items = [
        item("a/one", Capabilities::default()),
        item("a/two", Capabilities::default()),
        item("a/three", Capabilities::default()),
    ];
    let ready = projection(ModelMenuLoadState::Ready, ModelMenuCatalogState::default(), &items, 0);
    assert_eq!(visible_navigation_items_for_budget(ready, 7), 3);
}

#[test]
fn status_follows_provenance_and_retryable_failure_precedence() {
    assert_eq!(
        loaded_catalog_status_text(ModelMenuCatalogState {
            access_level: Some(AccessLevel::Authenticated),
            ..ModelMenuCatalogState::default()
        }),
        Some("Using an authenticated AI Gateway catalog.")
    );

    assert_eq!(
        loaded_catalog_status_text(ModelMenuCatalogState {
            access_level: Some(AccessLevel::Authenticated),
            source: Some(CredentialSource::Configured),
            ..ModelMenuCatalogState::default()
        }),
        Some("Provider catalog: models from profile settings.")
    );

    let cases = [
        (
            ModelMenuCatalogState {
                public_only_reason: Some(CatalogPublicOnlyReason::NoCredential),
                private_models_hidden: true,
                ..ModelMenuCatalogState::default()
            },
            "Using the public model catalog; sign in or use an API key for team-private models.",
        ),
        (
            ModelMenuCatalogState {
                public_only_reason: Some(CatalogPublicOnlyReason::TrogonaiLoginTeamRequired),
                private_models_hidden: true,
                ..ModelMenuCatalogState::default()
            },
            "Choose a Vercel team to load its private models.",
        ),
        (
            ModelMenuCatalogState {
                public_only_reason: Some(CatalogPublicOnlyReason::TrogonaiLoginRefreshRequired),
                private_models_hidden: true,
                ..ModelMenuCatalogState::default()
            },
            "Vercel sign-in must refresh before team-private models can load.",
        ),
        (
            ModelMenuCatalogState {
                public_only_reason: Some(CatalogPublicOnlyReason::CredentialRefreshFailed),
                private_models_hidden: true,
                ..ModelMenuCatalogState::default()
            },
            "Vercel sign-in refresh failed; using the public model catalog.",
        ),
        (
            ModelMenuCatalogState {
                public_only_reason: Some(CatalogPublicOnlyReason::AuthenticatedCredentialRejected),
                private_models_hidden: true,
                ..ModelMenuCatalogState::default()
            },
            "Your Gateway credential was rejected; using the public model catalog.",
        ),
        (
            ModelMenuCatalogState {
                failure: Some(ModelMenuFailure {
                    category: FailureCategory::Transport,
                    retryable: true,
                }),
                ..ModelMenuCatalogState::default()
            },
            "Could not reach AI Gateway; trogonai retries automatically.",
        ),
        (
            ModelMenuCatalogState {
                access_level: Some(AccessLevel::PublicOnly),
                source: None,
                public_only_reason: Some(CatalogPublicOnlyReason::NoCredential),
                private_models_hidden: true,
                failure: Some(ModelMenuFailure {
                    category: FailureCategory::RateLimited,
                    retryable: true,
                }),
            },
            "AI Gateway rate limited model discovery; trogonai retries automatically.",
        ),
        (
            ModelMenuCatalogState {
                access_level: Some(AccessLevel::Authenticated),
                source: Some(CredentialSource::Configured),
                failure: Some(ModelMenuFailure {
                    category: FailureCategory::Runtime,
                    retryable: true,
                }),
                ..ModelMenuCatalogState::default()
            },
            "Could not refresh model catalog; trogonai retries automatically.",
        ),
    ];

    for (state, expected) in cases {
        assert_eq!(loaded_catalog_status_text(state), Some(expected));
    }
}

#[test]
fn production_model_picker_labels_profile_catalog_without_gateway_sign_in_guidance() {
    let theme = RenderTheme::default();
    let items = [item("local/model", Capabilities::default())];
    let projection = projection(
        ModelMenuLoadState::Ready,
        ModelMenuCatalogState {
            access_level: Some(AccessLevel::Authenticated),
            source: Some(CredentialSource::Configured),
            ..ModelMenuCatalogState::default()
        },
        &items,
        0,
    );
    let row_count = menu_row_count(projection, 10);
    let rendered = (0..row_count)
        .map(|row| compose_model_menu_row(&theme, projection, row, 100, row_count))
        .collect::<Vec<_>>()
        .join("\n");

    assert!(rendered.contains("Provider catalog: models from profile settings."));
    assert!(!rendered.contains("Gateway"));
    assert!(!rendered.contains("sign in"));
}

#[test]
fn header_shows_only_vendor_filters_represented_by_the_catalog() {
    let theme = RenderTheme::default();
    let items = [
        item("anthropic/claude", Capabilities::default()),
        item("openai/gpt", Capabilities::default()),
        item("deepseek/v3", Capabilities::default()),
    ];
    let projection = projection(ModelMenuLoadState::Ready, ModelMenuCatalogState::default(), &items, 0);
    let header = compose_model_menu_row(&theme, projection, 0, 60, 3);
    for expected in ["[All]", "Anthropic", "OpenAI", "Others"] {
        assert!(header.contains(expected));
    }
    for omitted in ["xAI", "Z.AI", "…", "Provider "] {
        assert!(!header.contains(omitted));
    }
    assert!(visible_width_ignoring_ansi(&header) <= 60);
}

#[test]
fn header_hides_redundant_vendor_filters_for_a_single_vendor_catalog() {
    let theme = RenderTheme::default();
    let items = [
        item("gpt-5.6-sol", Capabilities::default()),
        item("gpt-5.4-mini", Capabilities::default()),
    ];
    let projection = projection(ModelMenuLoadState::Ready, ModelMenuCatalogState::default(), &items, 0);
    let header = compose_model_menu_row(&theme, projection, 0, 120, 3);
    assert!(header.contains("[All]"));
    for omitted in ["Anthropic", "OpenAI", "xAI", "Z.AI", "Others"] {
        assert!(!header.contains(omitted));
    }
}

#[test]
fn facts_share_a_left_aligned_column() {
    let theme = RenderTheme::default();
    let items = [
        item("tiny-provider/model", capabilities(Some(1_000_000), None, false)),
        item(
            "much-longer-provider/model",
            capabilities(Some(256_000), Some(128_000), false),
        ),
    ];
    let projection = projection(ModelMenuLoadState::Ready, ModelMenuCatalogState::default(), &items, 0);
    let rows = menu_row_count(projection, 20);
    let first = compose_model_menu_row(&theme, projection, 2, 80, rows);
    let second = compose_model_menu_row(&theme, projection, 3, 80, rows);
    let first_label = first.find("1M context").expect("first fact");
    let second_label = second.find("256K context").expect("second fact");
    assert_eq!(
        visible_width_ignoring_ansi(&first[..first_label]),
        visible_width_ignoring_ansi(&second[..second_label])
    );
}

#[test]
fn keeps_only_compact_facts_beside_the_model() {
    let theme = RenderTheme::default();
    let items = [item(
        "anthropic/claude-opus-4.8",
        capabilities(Some(1_000_000), Some(128_000), true),
    )];
    let projection = projection(ModelMenuLoadState::Ready, ModelMenuCatalogState::default(), &items, 0);
    let rows = menu_row_count(projection, 20);
    assert_eq!(rows, 3);
    let title = compose_model_menu_row(&theme, projection, 2, 100, rows);
    assert!(title.contains("anthropic/claude-opus-4.8"));
    assert!(title.contains("1M context · 128K output · Fast mode"));
    for omitted in ["Anthropic", "Current", "Reasoning", "Vision", "Tools"] {
        assert!(!title.contains(omitted));
    }
}
