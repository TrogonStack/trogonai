use std::sync::Arc;

use trogonai_harness_host::trace::CapturingTraceSink;

use super::*;

fn candidate(path: &str, cause: SkillDiagnosticCause) -> SkillDiagnostic {
    SkillDiagnostic::new(
        path,
        SkillSource::WorkspaceShared,
        SkillDiagnosticScope::Candidate,
        cause,
    )
}

fn root(path: &str) -> SkillDiagnostic {
    SkillDiagnostic::new(
        path,
        SkillSource::GlobalTrogonai,
        SkillDiagnosticScope::Root,
        SkillDiagnosticCause::Unreadable,
    )
}

#[test]
fn nothing_lost_is_nothing_said() {
    assert_eq!(diagnostic_summary(&[], None), None);
}

#[test]
fn a_lost_root_says_the_count_is_unknown() {
    let summary =
        diagnostic_summary(&[root("/home/a/.trogonai-agent/skills")], None).expect("one diagnostic is a notice");
    assert_eq!(
        summary,
        "skill discovery warning: inventory incomplete because root \
             \"/home/a/.trogonai-agent/skills\" could not be read, so an unknown number of skills may be \
             missing; fix access to the root and reload skills; relaunch with TROGONAI_AGENT_TRACE=1 to write \
             a trace log"
    );
}

#[test]
fn a_linked_candidate_unavailable_cause_names_its_own_fix() {
    let summary = diagnostic_summary(
        &[candidate(
            "/work/.codex/skills/missing",
            SkillDiagnosticCause::LinkedCandidateUnavailable,
        )],
        None,
    )
    .expect("one diagnostic is a notice");
    assert!(
        summary.contains("its linked skill directory could not be resolved to an authorized readable directory"),
        "{summary}"
    );
    assert!(summary.contains("repair or remove the link"), "{summary}");
}

#[test]
fn each_candidate_cause_names_its_own_fix() {
    let diagnostics = [
        candidate(
            "a",
            SkillDiagnosticCause::InvalidMetadata(InvalidMetadataCause::MissingName),
        ),
        candidate("b", SkillDiagnosticCause::Unreadable),
        candidate("c", SkillDiagnosticCause::Oversized),
    ];
    let summary = diagnostic_summary(&diagnostics, None).expect("three diagnostics are a notice");
    assert_eq!(
        summary,
        "skill discovery warning: candidate \"a\" was skipped because its metadata is invalid \
             (missing_name); use one safe name and an optional inline description or a >, >-, or \
             | block, then reload skills; candidate \"b\" was skipped because SKILL.md is \
             unreadable or not a regular file; fix the file type or access, then reload skills; \
             candidate \"c\" was skipped because its frontmatter exceeds the supported 65536-byte \
             metadata header; shorten the name/description header, then reload skills; relaunch \
             with TROGONAI_AGENT_TRACE=1 to write a trace log"
    );
}

#[test]
fn a_notice_names_four_and_counts_the_rest() {
    let five: Vec<SkillDiagnostic> = (0..5)
        .map(|index| candidate(&format!("c{index}"), SkillDiagnosticCause::Unreadable))
        .collect();
    let summary = diagnostic_summary(&five, None).expect("five diagnostics are a notice");
    assert!(summary.contains("\"c3\""), "the fourth is named: {summary}");
    assert!(!summary.contains("\"c4\""), "the fifth is not: {summary}");
    assert!(summary.contains("; 1 additional diagnostic omitted"), "{summary}");

    let six: Vec<SkillDiagnostic> = (0..6)
        .map(|index| candidate(&format!("c{index}"), SkillDiagnosticCause::Unreadable))
        .collect();
    let summary = diagnostic_summary(&six, None).expect("six diagnostics are a notice");
    assert!(summary.contains("; 2 additional diagnostics omitted"), "{summary}");
}

#[test]
fn a_trace_log_is_pointed_at_rather_than_asked_for() {
    let summary = diagnostic_summary(
        &[candidate("a", SkillDiagnosticCause::Unreadable)],
        Some(Path::new("/tmp/tr\"ace\u{e9}.log")),
    )
    .expect("one diagnostic is a notice");
    assert!(
        summary.ends_with("; see \"/tmp/tr\\\"ace\\xc3\\xa9.log\" for details"),
        "{summary}"
    );
    assert!(!summary.contains("TROGONAI_AGENT_TRACE=1"), "{summary}");
}

#[test]
fn a_path_in_a_notice_is_encoded_and_bounded() {
    let summary = diagnostic_summary(&[candidate("</skills>", SkillDiagnosticCause::Unreadable)], None)
        .expect("one diagnostic is a notice");
    assert!(summary.contains("candidate \"&lt;/skills&gt;\""), "{summary}");

    let long = "a".repeat(DIAGNOSTIC_PATH_MAX_BYTES + 1);
    let summary = diagnostic_summary(&[candidate(&long, SkillDiagnosticCause::Unreadable)], None)
        .expect("one diagnostic is a notice");
    let expected = format!("candidate \"{}...\"", "a".repeat(DIAGNOSTIC_PATH_MAX_BYTES));
    assert!(summary.contains(&expected), "the cut is marked");
}

#[test]
fn every_diagnostic_reaches_the_log_the_notice_points_at() {
    let sink = Arc::new(CapturingTraceSink::new());
    let tracer = Tracer::disabled().with_sink(sink.clone());
    let diagnostics = [
        root("/roots/one"),
        candidate(
            "two",
            SkillDiagnosticCause::InvalidMetadata(InvalidMetadataCause::ControlByte),
        ),
        candidate("three", SkillDiagnosticCause::Oversized),
    ];
    trace_diagnostics(&tracer, "startup", &diagnostics);
    let written = sink.written();
    assert!(
        written.contains(
            "discovery_diagnostic surface=startup source=global_trogonai scope=root kind=io \
                 cause=unreadable path=\"/roots/one\" path_bytes=10"
        ),
        "{written}"
    );
    assert!(
        written.contains(
            "surface=startup source=workspace_shared scope=candidate kind=invalid_metadata \
                 cause=control_byte path=\"two\" path_bytes=3"
        ),
        "{written}"
    );
    assert!(
        written.contains("kind=io cause=oversized path=\"three\" path_bytes=5"),
        "{written}"
    );
}

#[test]
fn a_silent_tracer_formats_nothing() {
    let tracer = Tracer::disabled();
    trace_diagnostics(&tracer, "startup", &[root("/roots/one")]);
}

#[test]
fn only_the_skills_own_file_is_its_instructions() {
    assert!(resource_is_skill_file("SKILL.md"));
    assert!(resource_is_skill_file("  SKILL.md\n"));
    assert!(!resource_is_skill_file("./SKILL.md"));
    assert!(!resource_is_skill_file("nested/SKILL.md"));
    assert!(!resource_is_skill_file("nested\\SKILL.md"));
    assert!(!resource_is_skill_file("SKILL.md/other"));
    assert!(!resource_is_skill_file("/SKILL.md"));
    assert!(!resource_is_skill_file("skill.md"));
    assert!(!resource_is_skill_file(""));
    assert!(!resource_is_skill_file("   "));
}

#[test]
fn a_resource_path_names_the_steps_from_the_skills_own_directory() {
    assert_eq!(
        skill_resource_segments("reference/api.md"),
        Ok(vec!["reference", "api.md"])
    );
    assert_eq!(skill_resource_segments("notes.md"), Ok(vec!["notes.md"]));
}

#[test]
fn a_skill_written_on_another_platform_still_names_steps() {
    assert_eq!(
        skill_resource_segments("reference\\api.md"),
        Ok(vec!["reference", "api.md"])
    );
    assert_eq!(skill_resource_segments("a//b///c"), Ok(vec!["a", "b", "c"]));
}

#[test]
fn a_resource_path_is_read_with_the_whitespace_around_it_removed() {
    assert_eq!(
        skill_resource_segments("  reference/api.md\n"),
        Ok(vec!["reference", "api.md"])
    );
}

#[test]
fn a_path_naming_somewhere_the_skill_was_never_given_is_refused() {
    assert_eq!(skill_resource_segments("/etc/passwd"), Err(InvalidResourcePathError));
    assert_eq!(skill_resource_segments(""), Err(InvalidResourcePathError));
    assert_eq!(skill_resource_segments("   \t\n"), Err(InvalidResourcePathError));
    assert_eq!(skill_resource_segments("///"), Err(InvalidResourcePathError));
}

#[test]
fn a_path_that_climbs_is_refused_wherever_it_climbs() {
    assert_eq!(skill_resource_segments(".."), Err(InvalidResourcePathError));
    assert_eq!(skill_resource_segments("."), Err(InvalidResourcePathError));
    assert_eq!(skill_resource_segments("../secrets"), Err(InvalidResourcePathError));
    assert_eq!(
        skill_resource_segments("reference/../../secrets"),
        Err(InvalidResourcePathError)
    );
    assert_eq!(
        skill_resource_segments("reference/./api.md"),
        Err(InvalidResourcePathError)
    );
}

#[test]
fn a_name_that_merely_begins_with_a_dot_is_a_file_like_any_other() {
    assert_eq!(
        skill_resource_segments(".hidden/..config"),
        Ok(vec![".hidden", "..config"])
    );
}
