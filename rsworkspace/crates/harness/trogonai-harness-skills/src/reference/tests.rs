use super::*;
use crate::contract::SkillSource;
use crate::skill::SkillName;
use std::path::PathBuf;

fn skill(name: &str, description: &str, source: SkillSource) -> Skill {
    Skill::new(
        SkillName::new(name).expect("test name is usable"),
        description.to_owned(),
        PathBuf::new(),
        source,
    )
}

#[test]
fn sigils_and_verbs_are_accepted_without_fuzzy_activation() {
    let skills = [
        skill("review", "review help", SkillSource::WorkspaceShared),
        skill("release-notes", "release help", SkillSource::GlobalTrogonai),
    ];
    let cases = [
        ("$review inspect this patch", vec![0]),
        ("please use the release-notes skill", vec![1]),
        ("apply review skill", vec![0]),
        ("activate the review skill", vec![0]),
        ("invoke release_notes skill", vec![1]),
        ("run the release notes skill for this patch", vec![1]),
        ("/review inspect this patch", vec![0]),
    ];

    for (prompt, expected) in cases {
        assert_eq!(match_explicit_skill_indices(prompt, &skills), expected, "{prompt}");
    }

    assert!(match_explicit_skill_indices("review this patch and write release notes", &skills).is_empty());
}

#[test]
fn natural_language_is_parsed_once_for_a_large_catalog() {
    let mut skills: Vec<Skill> = (0..128)
        .map(|index| skill(&format!("catalog-skill-{index}"), "", SkillSource::WorkspaceShared))
        .collect();
    skills[73] = skill("release-notes", "", SkillSource::WorkspaceShared);

    assert_eq!(
        match_explicit_skill_indices("Please invoke the release_notes skill for this patch.", &skills),
        vec![73]
    );
}

#[test]
fn negated_quoted_and_pasted_references_are_ignored() {
    let skills = [skill("review", "review help", SkillSource::WorkspaceShared)];
    let prompts = [
        "Do not use the review skill.",
        "Please do not apply the review skill.",
        "Explain why \"use the review skill\" is unsafe.",
        "\"use the review skill\" is only an example.",
        "A pasted example says: use the review skill.",
        "Please use the reviewer skill.",
        "Please use the review skills.",
        "Please use the review skillful workflow.",
        "Do not $review this patch.",
        "Do not use $review for this patch.",
        "The escaped \\$review stays text.",
        "The quoted \"$review\" stays text.",
        "The literal `$review` should remain text.",
    ];

    for prompt in prompts {
        assert!(match_explicit_skill_indices(prompt, &skills).is_empty(), "{prompt}");
    }
}

#[test]
fn ambiguous_duplicate_names_are_refused() {
    let skills = [
        skill("review", "workspace", SkillSource::WorkspaceShared),
        skill("review", "global", SkillSource::GlobalTrogonai),
    ];

    assert!(match_explicit_skill_indices("$review", &skills).is_empty());
}

#[test]
fn ambiguous_prompt_references_are_collected_for_explicit_loads() {
    let skills = [
        skill("review", "workspace", SkillSource::WorkspaceShared),
        skill("review", "global", SkillSource::GlobalTrogonai),
    ];

    assert_eq!(
        collect_explicit_skill_selections("$review this patch", &skills),
        vec![ExplicitSelection::Ambiguous("review")]
    );
}

#[test]
fn a_reference_survives_the_words_around_it() {
    let skills = [skill("release-notes", "", SkillSource::WorkspaceShared)];

    assert_eq!(
        match_explicit_skill_indices("use release notes skill now", &skills),
        vec![0]
    );
    assert!(match_explicit_skill_indices("use the release notes skilled worker", &skills).is_empty());
}

#[test]
fn at_path_regions_do_not_activate_dollar_references() {
    let skills = [
        skill("review", "review", SkillSource::WorkspaceShared),
        skill("release", "release", SkillSource::GlobalTrogonai),
    ];
    for prompt in [
        "@./$review.txt",
        "@\"./$review.txt\"",
        "@\"./a\\\"$review.txt\"",
        "Use @\"review skill\"",
        "@\"broken$review",
    ] {
        assert!(
            collect_explicit_skill_selections(prompt, &skills).is_empty(),
            "{prompt}"
        );
    }
    for prompt in [
        "$release @./$review.txt",
        "Use release skill @\"./$review.txt\"",
        "@./$review.txt use $release",
    ] {
        assert_eq!(match_explicit_skill_indices(prompt, &skills), vec![1], "{prompt}");
    }
}

#[test]
fn multiple_mentions_are_returned_in_request_order() {
    let skills = [
        skill("review", "review help", SkillSource::WorkspaceShared),
        skill("release", "release help", SkillSource::GlobalTrogonai),
    ];
    assert_eq!(
        match_explicit_skill_indices("Please work with $release, then $review and $release again.", &skills),
        vec![1, 0]
    );
}

#[test]
fn mid_prompt_dollar_references_do_not_match_composite_names() {
    let skills = [
        skill("release", "release", SkillSource::GlobalTrogonai),
        skill("review", "review", SkillSource::GlobalTrogonai),
        skill("release and review", "composite", SkillSource::GlobalTrogonai),
    ];
    assert_eq!(
        match_explicit_skill_indices("Use $release and $review skill", &skills),
        vec![0, 1]
    );
}

#[test]
fn never_negation_is_preserved_across_invocation_forms() {
    let skills = [skill(
        "acceptance-workflow",
        "workflow help",
        SkillSource::WorkspaceShared,
    )];
    for prompt in [
        "Never use $acceptance-workflow. Calculate 17 times 19 and do not modify files.",
        "Never $acceptance-workflow.",
        "Never apply $acceptance-workflow.",
        "NEVER USE $acceptance-workflow.",
    ] {
        assert!(match_explicit_skill_indices(prompt, &skills).is_empty(), "{prompt}");
    }
    assert_eq!(
        match_explicit_skill_indices("Never modify files; use $acceptance-workflow to review them.", &skills),
        vec![0]
    );
}

#[test]
fn markdown_code_spans_and_fences_hide_dollar_references() {
    let skills = [
        skill("review", "review help", SkillSource::WorkspaceShared),
        skill("release", "release help", SkillSource::GlobalTrogonai),
    ];
    for prompt in [
        "The literal ``$review`` stays text; use $release.",
        "Example:\n```sh\nprintf '`'\n$review\n```\nUse $release.",
        "Example:\n~~~sh\n$review\n~~~\nUse $release.",
        "Use $release.\n~~~\n$review\nNo closing fence",
    ] {
        assert_eq!(match_explicit_skill_indices(prompt, &skills), vec![1], "{prompt}");
    }
}
