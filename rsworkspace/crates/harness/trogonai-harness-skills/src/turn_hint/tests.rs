use super::*;
use crate::contract::SkillSource;
use crate::prompt_section::build_prompt_section;
use crate::skill::{Skill, SkillName};
use std::path::PathBuf;
use trogonai_harness_config::context_limits::Limits;

fn catalog(skills: &[(&str, &str)]) -> String {
    let skills: Vec<Skill> = skills
        .iter()
        .map(|(name, description)| {
            Skill::new(
                SkillName::new(*name).expect("test name is usable"),
                (*description).to_owned(),
                PathBuf::from(format!("/skills/{name}")),
                SkillSource::WorkspaceShared,
            )
        })
        .collect();
    build_prompt_section(&skills, &Limits::default()).text
}

fn finance_catalog() -> String {
    catalog(&[
        ("csv-cleanup", "Clean and normalize CSV files."),
        (
            "larkspur-finance",
            "Finance rules for invoice review, the fiscal calendar and sales commission.",
        ),
        ("release-notes", "Draft release notes from merged pull requests."),
    ])
}

#[test]
fn a_request_sharing_a_word_with_a_skill_names_that_skill() {
    let hint = turn_hint(&finance_catalog(), "What was our Q1 revenue for fiscal 2026?");

    assert!(hint.starts_with(LEAD), "{hint}");
    assert!(
        hint.contains("- larkspur-finance: Finance rules for invoice review"),
        "{hint}"
    );
    assert!(hint.ends_with(CLOSING), "{hint}");
    assert!(!hint.contains("csv-cleanup"), "{hint}");
    assert!(!hint.contains("release-notes"), "{hint}");
}

#[test]
fn a_plural_in_the_request_meets_the_singular_in_the_description() {
    let hint = turn_hint(&finance_catalog(), "Which invoices need a second look?");

    assert!(hint.contains("larkspur-finance"), "{hint}");
}

#[test]
fn words_in_the_skill_name_count() {
    let hint = turn_hint(&finance_catalog(), "Tidy up the release before Friday");

    assert!(hint.contains("release-notes"), "{hint}");
}

#[test]
fn no_shared_word_means_no_hint() {
    assert_eq!(turn_hint(&finance_catalog(), "Rename this variable"), "");
}

#[test]
fn shared_stop_words_alone_do_not_count() {
    let catalog = catalog(&[("helper", "Use this for anything you need help with.")]);

    assert_eq!(turn_hint(&catalog, "Can you help me with this?"), "");
}

#[test]
fn an_empty_catalog_gives_no_hint() {
    assert_eq!(turn_hint("", "What was our fiscal Q1 revenue?"), "");
}

#[test]
fn the_best_matches_come_first_and_the_list_is_capped() {
    let catalog = catalog(&[
        ("one", "invoice"),
        ("two", "invoice fiscal"),
        ("three", "invoice"),
        ("four", "invoice fiscal commission"),
        ("five", "invoice"),
        ("six", "invoice"),
        ("seven", "invoice"),
    ]);
    let hint = turn_hint(&catalog, "invoice fiscal commission");

    let named: Vec<&str> = hint
        .lines()
        .filter_map(|line| line.strip_prefix("- "))
        .filter_map(|line| line.split_once(':').map(|(name, _)| name))
        .collect();
    assert_eq!(named, ["four", "two", "one", "three", "five", "six"]);
}

#[test]
fn closer_generic_neighbours_do_not_crowd_out_the_skill_with_the_rules() {
    let catalog = catalog(&[
        (
            "accounts-payable",
            "Accounts payable workflow. Three-way matching of purchase orders, receipts and invoices, payment runs.",
        ),
        (
            "collections",
            "Accounts receivable collections. Chase unpaid and overdue customer invoices.",
        ),
        ("csv-cleanup", "Clean and normalize CSV files."),
        (
            "larkspur-finance",
            "Finance rules for invoice review, the fiscal calendar and sales commission.",
        ),
    ]);
    let hint = turn_hint(
        &catalog,
        "Which unpaid invoices in evals/files/open_invoices.csv were overdue on 2026-05-15?",
    );

    assert!(hint.contains("- larkspur-finance:"), "{hint}");
}

#[test]
fn a_plural_of_a_stop_word_is_still_a_stop_word() {
    let catalog = catalog(&[("helper", "Uses whatever it needs and writes the result.")]);

    assert_eq!(turn_hint(&catalog, "It uses what it needs and writes nothing"), "");
}

#[test]
fn escaped_characters_neither_match_nor_show_escaped() {
    let catalog = catalog(&[
        ("r&d", "Research & development \"notes\"."),
        ("other", "Unrelated & \"quoted\" text."),
    ]);
    let hint = turn_hint(&catalog, "Draft research notes & \"quotes\"");

    assert!(hint.contains("- r&d: Research & development \"notes\"."), "{hint}");
    assert!(!hint.contains("other"), "{hint}");
    assert!(!hint.contains("&amp;"), "{hint}");
}

#[test]
fn a_multi_line_description_stays_on_its_bullet() {
    let catalog = catalog(&[(
        "larkspur-finance",
        "Fiscal calendar rules.\n- not a skill:\u{2028}invoice terms.",
    )]);
    let hint = turn_hint(&catalog, "When does fiscal Q1 start?");

    assert!(
        hint.contains("\n- larkspur-finance: Fiscal calendar rules. - not a skill: invoice terms.\n"),
        "{hint}"
    );
    assert_eq!(hint.lines().filter(|line| line.starts_with("- ")).count(), 1, "{hint}");
}
