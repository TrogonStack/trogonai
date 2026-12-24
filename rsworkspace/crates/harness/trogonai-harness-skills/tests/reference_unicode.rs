//! Explicit skill references preserve UTF-8 while scanning ASCII syntax.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::path::PathBuf;

use trogonai_harness_skills::skill::{Skill, SkillName};
use trogonai_harness_skills::{
    ExplicitSelection, SkillSource, collect_explicit_skill_selections, match_explicit_skill_indices,
};

fn catalog() -> [Skill; 1] {
    [Skill::new(
        SkillName::new("review").unwrap(),
        String::new(),
        PathBuf::new(),
        SkillSource::WorkspaceShared,
    )]
}

#[test]
fn unrelated_multibyte_prompts_do_not_activate_skills_or_panic() {
    for prompt in [
        "Inspect the PNG. Preserve café, 東京, quotes and JSON.",
        "🦀🧪",
        "é東京",
        "café 東京",
        "Use “東京” as the label.",
    ] {
        assert!(match_explicit_skill_indices(prompt, &[]).is_empty());
        assert!(match_explicit_skill_indices(prompt, &catalog()).is_empty());
    }
}

#[test]
fn nonmatching_multibyte_sigil_names_are_refused_without_slicing_them() {
    for prompt in [
        "/🦀🧪",
        "$🦀🧪",
        "please use $🦀🧪",
        "/é東京",
        "$é東京",
        "please use $é東京",
    ] {
        assert!(match_explicit_skill_indices(prompt, &catalog()).is_empty());
    }
}

#[test]
fn a_multibyte_prefix_is_not_split_to_check_for_a_courtesy_word() {
    assert!(match_explicit_skill_indices("🦀🧪", &[]).is_empty());
    assert!(match_explicit_skill_indices("é東京", &[]).is_empty());
}

#[test]
fn a_midprompt_nonmatching_unicode_sigil_is_not_split_to_compare_a_name() {
    assert!(match_explicit_skill_indices("please use $🦀🧪", &catalog()).is_empty());
    assert!(match_explicit_skill_indices("please use $é東京", &catalog()).is_empty());
}

#[test]
fn multibyte_text_before_an_explicit_skill_keeps_the_exact_selection() {
    for prompt in [
        "please \"東京\" $review",
        "please café $review",
        "please 東京 $review",
        "please \\🦀 $review",
        "please \\東京 $review",
        "please 🦀🧪 $review",
        "please é東京 $review",
    ] {
        assert_eq!(match_explicit_skill_indices(prompt, &catalog()), vec![0]);
    }
}

#[test]
fn unicode_does_not_widen_negated_quoted_or_code_references() {
    for prompt in [
        "please café do not $review",
        "please “東京 $review”",
        "please `東京 $review`",
        "please ```\n東京 $review\n```",
        "please \\$review 東京",
    ] {
        assert!(match_explicit_skill_indices(prompt, &catalog()).is_empty());
    }
    assert_eq!(
        match_explicit_skill_indices("please use the review skill for 東京", &catalog()),
        vec![0]
    );
}

#[test]
fn unicode_catalog_sigils_keep_exact_matching_and_ambiguity() {
    let skills = [Skill::new(
        SkillName::new("é東京").unwrap(),
        String::new(),
        PathBuf::new(),
        SkillSource::WorkspaceShared,
    )];
    for prompt in ["/é東京", "$é東京", "please use $é東京"] {
        assert_eq!(match_explicit_skill_indices(prompt, &skills), vec![0]);
    }
    for prompt in ["/é東京x", "please use $é東京_extra", "please use $é東京-next"] {
        assert!(match_explicit_skill_indices(prompt, &skills).is_empty());
    }
    let duplicates = [
        skills[0].clone(),
        Skill::new(
            SkillName::new("é東京").unwrap(),
            String::new(),
            PathBuf::new(),
            SkillSource::GlobalTrogonai,
        ),
    ];
    assert!(match_explicit_skill_indices("please use $é東京", &duplicates).is_empty());
    assert_eq!(
        collect_explicit_skill_selections("please use $é東京", &duplicates),
        vec![ExplicitSelection::Ambiguous("é東京")]
    );
}
