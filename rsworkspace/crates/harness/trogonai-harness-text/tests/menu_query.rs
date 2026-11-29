//! Shared menu matching policy acceptance.
use std::hint::black_box;
use std::time::Instant;

use trogonai_harness_text::menu_query::{Field, Query, Tier, filter_floor};

#[test]
fn literal_names_rank_before_words_and_fuzzy_names() {
    let query = Query::new("gpt4");
    assert_eq!(query.rank(&[Field::name("gpt4")]), Some((Tier::Exact, 0)));
    assert_eq!(query.rank(&[Field::name("gpt4-mini")]), Some((Tier::Prefix, 0)));
    assert_eq!(query.rank(&[Field::name("provider/gpt4")]), Some((Tier::Substring, 0)));
    assert_eq!(query.rank(&[Field::name("gpt-4")]), Some((Tier::Words, 0)));
    assert_eq!(query.rank(&[Field::name("great-project-4")]), Some((Tier::Fuzzy, 0)));
    assert!(query.rank(&[Field::text("great-project-4")]).is_none());
}

#[test]
fn every_word_must_match_an_advertised_field_and_ties_choose_the_first() {
    let query = Query::new("review docs");
    assert_eq!(
        query.rank(&[Field::name("review"), Field::text("reads docs")]),
        Some((Tier::Words, 0))
    );
    assert!(
        query
            .rank(&[Field::name("review"), Field::text("reads files")])
            .is_none()
    );
    assert_eq!(
        Query::new("review").rank(&[Field::name("review"), Field::name("review")]),
        Some((Tier::Exact, 0))
    );
    assert!(Query::new("!!!").rank(&[Field::name("review")]).is_none());
    assert_eq!(
        Query::new("!!!").rank(&[Field::text("look!!!")]),
        Some((Tier::Substring, 0))
    );
}

#[test]
fn fuzzy_budget_counts_unicode_characters_and_long_literals_still_match() {
    let at_limit = "a ".repeat(32);
    assert!(Query::new(&at_limit).rank(&[Field::name("alpha")]).is_some());
    let beyond = format!("{}a a", at_limit);
    assert!(Query::new(&beyond).rank(&[Field::name("alpha")]).is_none());
    let literal = "é".repeat(65);
    assert_eq!(
        Query::new(&literal).rank(&[Field::name(&literal)]),
        Some((Tier::Exact, 0))
    );
    let unicode_query = "é".repeat(64);
    let separated = unicode_query.chars().map(|c| format!("{c}-")).collect::<String>();
    assert_eq!(
        Query::new(&unicode_query).rank(&[Field::name(&separated)]),
        Some((Tier::Words, 0))
    );
    assert!(
        Query::new(&(unicode_query + "é"))
            .rank(&[Field::name(&separated)])
            .is_none()
    );
}

#[test]
fn literal_floor_hides_near_misses_without_changing_base_order() {
    let query = Query::new("model");
    let labels = ["mode-line", "model", "model-list"];
    let floor = filter_floor(labels.iter().map(|label| query.rank(&[Field::name(label)])));
    let retained: Vec<_> = labels
        .iter()
        .filter(|label| query.rank(&[Field::name(label)]).is_some_and(|(tier, _)| tier >= floor))
        .copied()
        .collect();
    assert_eq!(retained, ["model", "model-list"]);
}

#[test]
fn long_paste_workload_remains_bounded_as_query_bytes_grow() {
    for bytes in [128, 4_096, 131_072, 1_048_576] {
        let paste = "a".repeat(bytes);
        let fields = [
            Field::name("rust/provider-model"),
            Field::text("short advertised description"),
        ];
        let started = Instant::now();
        for _ in 0..10_000 {
            let query = Query::new(black_box(&paste));
            assert!(query.rank(black_box(&fields)).is_none());
        }
        println!(
            "paste_bytes={bytes} preparations_and_field_scans=10000 elapsed_us={}",
            started.elapsed().as_micros()
        );
    }
}
