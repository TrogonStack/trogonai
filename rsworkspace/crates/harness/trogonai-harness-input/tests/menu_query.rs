//! Public model picker query regressions.
use trogonai_harness_input::model_query::{ModelMatch, ModelQuery};
use trogonai_harness_input::picker::{filter_annotated_labels, matching_labels};

#[test]
fn fuzzy_model_queries_preserve_non_ascii_identity() {
    assert_eq!(ModelQuery::new("é4").rank("provider/écho-4"), ModelMatch::Fuzzy);
    assert_eq!(ModelQuery::new("é4").rank("provider/echo-4"), ModelMatch::None);
}

#[test]
fn long_model_pastes_only_match_as_typed() {
    let query = "a ".repeat(65);
    assert_eq!(ModelQuery::new(&query).rank("provider/alpha"), ModelMatch::None);
}

#[test]
fn provider_label_filter_keeps_annotations_and_literal_floor_aligned() {
    assert_eq!(
        matching_labels("cdx", ["codex", "gateway"]).collect::<Vec<_>>(),
        ["codex"]
    );
    let mut labels = ["great-project-team", "gpt", "gpt-next"];
    let mut annotations = ["fuzzy", "current", "next"];
    assert_eq!(filter_annotated_labels("gpt", &mut labels, &mut annotations, 3), 2);
    assert_eq!(&labels[..2], ["gpt", "gpt-next"]);
    assert_eq!(&annotations[..2], ["current", "next"]);
}

#[test]
fn short_exact_model_names_outrank_provider_substrings() {
    assert!(ModelQuery::new("gpt").rank("provider/gpt") > ModelQuery::new("gpt").rank("gpt-provider/other"));
}

#[test]
fn full_model_names_break_ties_before_short_names() {
    let query = ModelQuery::new("gpt");
    assert!(query.rank("gpt") > query.rank("provider/gpt"));
    assert!(query.rank("gpt-next") > query.rank("provider/gpt-next"));
}
