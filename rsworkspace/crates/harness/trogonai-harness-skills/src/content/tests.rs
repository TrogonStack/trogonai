use trogonai_harness_config::context_limits::{Limit, LimitSource};

use super::*;

fn limits(chunk: usize, file: usize) -> Limits {
    let mut limits = Limits::default();
    limits.set(
        Name::SkillChunkBytes,
        Resolved {
            limit: Limit::Bytes(chunk),
            source: LimitSource::CommandLine,
        },
    );
    limits.set(
        Name::SkillFileBytes,
        Resolved {
            limit: Limit::Bytes(file),
            source: LimitSource::CommandLine,
        },
    );
    limits
}

fn loaded(execution: SkillExecution) -> SkillOutput {
    match execution {
        SkillExecution::Loaded(output) => output,
        other => panic!("expected content, got {other:?}"),
    }
}

fn refused(execution: SkillExecution) -> SkillOutput {
    match execution {
        SkillExecution::Failure(output) => output,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn a_resource_that_fits_whole_is_handed_over_with_nowhere_left_to_continue() {
    let read = SkillResourceRead::whole("Deploy by pressing the button.\n");

    let output = loaded(skill_content("deploy", "SKILL.md", &read, 0, &limits(4096, 4096), ""));

    assert_eq!(
        output.model_output,
        concat!(
            "<skill_content name=\"deploy\" resource=\"SKILL.md\" offset=\"0\" next_offset=\"31\">\n",
            "Deploy by pressing the button.\n",
            "\n</skill_content>",
        )
    );
    assert_eq!(output.notice, None);
}

#[test]
fn a_resource_longer_than_one_chunk_says_where_the_next_chunk_starts() {
    let read = SkillResourceRead::whole("first line\nsecond line\nthird line\n");

    let output = loaded(skill_content("deploy", "SKILL.md", &read, 0, &limits(20, 4096), ""));

    assert!(output.model_output.contains("next_offset=\"11\""));
    assert!(output.model_output.contains("action=\"truncated\""));
    assert!(
        output
            .notice
            .as_deref()
            .is_some_and(|notice| notice.contains("continue with offset=11"))
    );
}

#[test]
fn a_chunk_is_cut_at_a_line_rather_than_in_the_middle_of_one() {
    let read = SkillResourceRead::whole("first line\nsecond line\n");

    let output = loaded(skill_content("deploy", "SKILL.md", &read, 0, &limits(15, 4096), ""));

    assert!(output.model_output.contains(">\nfirst line\n\n<context_limit"));
}

#[test]
fn a_second_chunk_starts_where_the_first_one_said_it_would() {
    let read = SkillResourceRead::whole("first line\nsecond line\n");

    let output = loaded(skill_content("deploy", "SKILL.md", &read, 11, &limits(4096, 4096), ""));

    assert!(output.model_output.contains("offset=\"11\" next_offset=\"23\""));
    assert!(output.model_output.contains("second line"));
    assert_eq!(output.notice, None);
}

#[test]
fn an_offset_past_the_end_is_refused_rather_than_answered_with_nothing() {
    let read = SkillResourceRead::whole("short\n");

    let output = refused(skill_content("deploy", "SKILL.md", &read, 99, &limits(4096, 4096), ""));

    assert_eq!(
        output.model_output,
        "skill offset must be at a valid UTF-8 boundary within the selected resource"
    );
}

#[test]
fn an_offset_landing_inside_a_character_is_refused_rather_than_rounded() {
    let read = SkillResourceRead::whole("café\n");

    let output = refused(skill_content("deploy", "SKILL.md", &read, 4, &limits(4096, 4096), ""));

    assert_eq!(
        output.model_output,
        "skill offset must be at a valid UTF-8 boundary within the selected resource"
    );
}

#[test]
fn a_file_the_ceiling_cut_short_says_so_where_the_content_runs_out() {
    let read = SkillResourceRead {
        text: String::from("as much as was allowed\n"),
        observed_bytes: 9000,
        content_hash: None,
    };

    let output = loaded(skill_content("deploy", "SKILL.md", &read, 0, &limits(4096, 4096), ""));

    assert!(
        output
            .model_output
            .contains("name=\"skill_file_bytes\" action=\"blocked_remainder\"")
    );
    assert!(
        output
            .notice
            .as_deref()
            .is_some_and(|notice| notice.contains("remainder blocked"))
    );
}

#[test]
fn asking_past_the_end_of_a_file_the_ceiling_cut_short_says_why_there_is_no_more() {
    let read = SkillResourceRead {
        text: String::from("as much as was allowed\n"),
        observed_bytes: 9000,
        content_hash: None,
    };

    let output = refused(skill_content("deploy", "SKILL.md", &read, 23, &limits(4096, 4096), ""));

    assert!(
        output
            .model_output
            .contains("name=\"skill_file_bytes\" action=\"blocked_remainder\"")
    );
}

#[test]
fn a_chunk_ceiling_with_no_room_at_all_refuses_rather_than_answers_empty() {
    let read = SkillResourceRead::whole("a line nobody was given room for\n");

    let output = refused(skill_content("deploy", "SKILL.md", &read, 0, &limits(0, 4096), ""));

    assert_eq!(
        output.model_output,
        skill_chunk_blocked_marker("deploy", "SKILL.md", 33, limits(0, 4096).get(Name::SkillChunkBytes), 0,)
    );
}

#[test]
fn a_name_that_would_be_read_as_markup_is_quoted_into_the_content_as_text() {
    let read = SkillResourceRead::whole("body\n");

    let output = loaded(skill_content(
        "de\"ploy",
        "as<sets>.md",
        &read,
        0,
        &limits(4096, 4096),
        "",
    ));

    assert!(
        output
            .model_output
            .starts_with("<skill_content name=\"de&quot;ploy\" resource=\"as&lt;sets&gt;.md\" offset=\"0\"")
    );
}

#[test]
fn an_empty_resource_is_content_rather_than_a_ceiling_nobody_hit() {
    let read = SkillResourceRead::whole("");

    let output = loaded(skill_content("deploy", "SKILL.md", &read, 0, &limits(1024, 4096), ""));

    assert_eq!(
        output.model_output,
        concat!(
            "<skill_content name=\"deploy\" resource=\"SKILL.md\" offset=\"0\" next_offset=\"0\">\n",
            "\n</skill_content>",
        )
    );
}
