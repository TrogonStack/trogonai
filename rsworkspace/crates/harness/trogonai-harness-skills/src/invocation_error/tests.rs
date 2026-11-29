use std::path::PathBuf;

use super::*;
use crate::contract::SkillSource;
use crate::skill::SkillName;

const MISSING_FALLBACK: &str = "Skill not found. Refresh available skills and retry with an advertised name.";
const NOT_FOUND_FALLBACK: &str = "Skill was not found at the advertised location. Refresh available skills and retry with an advertised name and location.";

fn limit(max_bytes: usize) -> OutputLimit {
    OutputLimit { max_bytes }
}

fn skill(name: &str, path: &str) -> Skill {
    Skill::new(
        SkillName::new(name).expect("a name a test wrote"),
        String::from("Deploys things."),
        PathBuf::from(path),
        SkillSource::WorkspaceShared,
    )
}

#[test]
fn a_name_nobody_advertises_is_quoted_back_with_what_to_do_about_it() {
    assert_eq!(
        missing_skill("deploy", limit(4096)),
        "Skill \"deploy\" not found. Refresh available skills and retry with an advertised name."
    );
}

#[test]
fn a_name_that_would_be_read_as_markup_is_quoted_back_as_text() {
    let message = missing_skill("</skill><injected>", limit(4096));
    assert!(
        message.starts_with("Skill \"&lt;/skill&gt;&lt;injected&gt;\" not found."),
        "{message}"
    );
}

#[test]
fn a_name_too_long_for_the_message_is_cut_and_shown_to_have_been_cut() {
    let message = missing_skill(&"a".repeat(100), limit(100));
    assert_eq!(
        message,
        format!(
            "Skill \"{}...\" not found. Refresh available skills and retry with an advertised name.",
            "a".repeat(18)
        )
    );
    assert_eq!(message.len(), 100);
}

#[test]
fn a_limit_with_no_room_for_a_name_gets_the_sentence_that_names_nothing() {
    assert_eq!(missing_skill("deploy", limit(81)), MISSING_FALLBACK);
}

#[test]
fn a_cut_never_lands_inside_an_escape_it_would_leave_half_written() {
    let message = missing_skill(&"&".repeat(10), limit(94));
    assert!(message.starts_with("Skill \"&amp;&amp;...\""), "{message}");
}

#[test]
fn a_name_and_a_location_are_both_named_when_both_fit() {
    assert_eq!(
        exact_skill_not_found("deploy", "/work/.trogonai-agent/skills/deploy", limit(4096)),
        "Skill \"deploy\" was not found at advertised location \"/work/.trogonai-agent/skills/deploy\". Refresh available skills and retry with an advertised name and location."
    );
}

#[test]
fn a_location_long_enough_to_crowd_out_the_name_does_not_get_to() {
    let message = exact_skill_not_found(&"n".repeat(300), &"p".repeat(300), limit(500));
    assert!(message.contains(&"n".repeat(256)), "{message}");
    assert!(message.contains(&"p".repeat(116)), "{message}");
    assert_eq!(message.len(), 500);
}

#[test]
fn a_limit_with_no_room_for_either_half_gets_the_sentence_that_names_neither() {
    assert_eq!(
        exact_skill_not_found("deploy", "/work/deploy", limit(128)),
        NOT_FOUND_FALLBACK
    );
}

#[test]
fn a_skill_answering_to_another_name_says_the_catalog_moved_underneath() {
    assert_eq!(
        skill_location_mismatch("deploy", "/work/.trogonai-agent/skills/release", limit(4096)),
        "Skill \"deploy\" does not match the skill advertised at location \"/work/.trogonai-agent/skills/release\". Refresh available skills and retry with the advertised name and location."
    );
}

#[test]
fn a_name_two_roots_define_is_answered_with_both_places_it_is_defined() {
    let skills = [skill("deploy", "/a/deploy"), skill("deploy", "/b/deploy")];
    assert_eq!(
        ambiguous_skill(&skills, "deploy", limit(4096)),
        "Skill \"deploy\" is ambiguous. Retry with the name and one advertised location: \"/a/deploy\", \"/b/deploy\"."
    );
}

#[test]
fn a_skill_of_another_name_is_not_offered_as_somewhere_this_one_lives() {
    let skills = [skill("deploy", "/a/deploy"), skill("release", "/b/release")];
    let message = ambiguous_skill(&skills, "deploy", limit(4096));
    assert!(!message.contains("/b/release"), "{message}");
}

#[test]
fn a_place_that_does_not_fit_is_counted_rather_than_dropped_in_silence() {
    let skills = [
        skill("deploy", "/a/deploy"),
        skill("deploy", "/b/deploy"),
        skill("deploy", "/c/deploy"),
    ];
    let message = ambiguous_skill(&skills, "deploy", limit(250));
    assert_eq!(
        message,
        "Skill \"deploy\" is ambiguous. Retry with the name and one advertised location: \"/a/deploy\"; 2 additional advertised locations omitted by the 250-byte tool-result limit. Refresh available skills and retry with an advertised name and location."
    );
    assert!(message.len() <= 250, "{}", message.len());
}

#[test]
fn an_ambiguity_that_fits_nowhere_still_says_how_many_places_there_were() {
    let skills = [skill("deploy", "/a/deploy"), skill("deploy", "/b/deploy")];
    let message = ambiguous_skill(&skills, "deploy", limit(200));
    assert_eq!(
        message,
        "Requested skill name is ambiguous; all 2 advertised locations were omitted by the 200-byte tool-result limit. Refresh available skills and retry with an advertised name and location."
    );
}

#[test]
fn one_omitted_place_is_counted_in_the_singular() {
    let skills = [
        skill("deploy", "/a/deploy"),
        skill("deploy", "/b/deploy"),
        skill("deploy", &format!("/c/{}", "d".repeat(200))),
    ];
    let message = ambiguous_skill(&skills, "deploy", limit(300));
    assert!(
        message.contains("\"/a/deploy\", \"/b/deploy\"; 1 additional advertised location omitted"),
        "{message}"
    );
    assert!(message.len() <= 300, "{}", message.len());
}

#[test]
fn a_location_that_would_be_read_as_markup_is_offered_as_text() {
    let skills = [skill("deploy", "/a/\"><injected>"), skill("deploy", "/b/deploy")];
    let message = ambiguous_skill(&skills, "deploy", limit(4096));
    assert!(message.contains("&quot;&gt;&lt;injected&gt;"), "{message}");
    assert!(!message.contains("<injected>"), "{message}");
}

/// Caps below [`OutputLimit::MIN_CONFIGURED_BYTES`] are left out on purpose:
/// there the shared truncation notice is longer than the cap it announces,
/// and every tool result overruns, not only these.
#[test]
fn no_message_outgrows_the_cap_it_was_built_to_fit() {
    for max_bytes in [256usize, 512, 1024, 4096] {
        for message in [
            missing_skill(&"a".repeat(4096), limit(max_bytes)),
            exact_skill_not_found(&"a".repeat(4096), &"b".repeat(4096), limit(max_bytes)),
            skill_location_mismatch(&"a".repeat(4096), &"b".repeat(4096), limit(max_bytes)),
            ambiguous_skill(
                &[skill("deploy", &"/a/".repeat(600)), skill("deploy", "/b")],
                "deploy",
                limit(max_bytes),
            ),
        ] {
            assert!(message.len() <= max_bytes, "{max_bytes}: {}", message.len());
        }
    }
}
