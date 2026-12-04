use trogonai_harness_config::context_limits::{Limit, LimitSource};

use super::*;

fn commanded(bytes: usize) -> Resolved {
    Resolved {
        limit: Limit::Bytes(bytes),
        source: LimitSource::CommandLine,
    }
}

#[test]
fn a_chunk_asked_for_past_the_ceiling_says_which_ceiling_and_which_offset() {
    assert_eq!(
        skill_chunk_blocked_marker("deploy", "assets/plan.md", 9000, commanded(4096), 8192),
        "<context_limit name=\"skill_chunk_bytes\" action=\"blocked\" skill=\"deploy\" resource=\"assets/plan.md\" observed_bytes=\"9000\" effective_bytes=\"4096\" source=\"command line\" offset=\"8192\" override=\"--context-limit skill_chunk_bytes=BYTES|off\" />"
    );
}

#[test]
fn a_file_whose_rest_is_out_of_reach_says_so_where_the_content_ends() {
    assert_eq!(
        skill_file_blocked_marker("assets/plan.md", 9000, commanded(4096)),
        "<context_limit name=\"skill_file_bytes\" action=\"blocked_remainder\" observed_bytes=\"9000\" effective_bytes=\"4096\" source=\"command line\" resource=\"assets/plan.md\" override=\"--context-limit skill_file_bytes=BYTES|off\" />"
    );
}

#[test]
fn the_marker_appends_to_content_it_did_not_write() {
    let mut out = String::from("...body\n");
    write_skill_file_blocked_marker(&mut out, "assets/plan.md", 9000, commanded(4096));
    assert!(out.starts_with("...body\n<context_limit "), "{out}");
}

#[test]
fn the_person_is_told_which_flag_raises_the_ceiling_a_file_hit() {
    assert_eq!(
        skill_file_blocked_notice("deploy", "assets/plan.md", 9000, commanded(4096)),
        "[context] skill resource \"deploy/assets/plan.md\" remainder blocked: observed=9000 bytes effective=4096 bytes source=command line; override with --context-limit skill_file_bytes=BYTES|off"
    );
}

#[test]
fn the_person_is_told_where_to_continue_from_as_well_as_what_to_change() {
    assert_eq!(
        skill_chunk_notice("deploy", "assets/plan.md", 9000, commanded(4096), 4096),
        "[context] skill resource \"deploy/assets/plan.md\" truncated: observed=9000 bytes effective=4096 bytes source=command line; continue with offset=4096 or override with --context-limit skill_chunk_bytes=BYTES|off"
    );
}

#[test]
fn a_ceiling_nobody_raised_is_still_attributed_to_whoever_left_it_there() {
    let notice = skill_chunk_notice(
        "deploy",
        "assets/plan.md",
        9000,
        Resolved {
            limit: Limit::Bytes(4096),
            source: LimitSource::CompiledDefault,
        },
        4096,
    );
    assert!(notice.contains("source=compiled default"), "{notice}");
}

#[test]
fn a_name_carrying_an_escape_sequence_is_shown_rather_than_obeyed() {
    for text in [
        skill_chunk_notice("bad\"\u{1b}", "asset\n.txt", 20, commanded(4), 4),
        skill_file_blocked_notice("bad\"\u{1b}", "asset\n.txt", 20, commanded(4)),
    ] {
        assert!(text.contains("bad&quot;&#x1b;/asset&#x0a;.txt"), "{text}");
        assert!(!text.contains('\u{1b}'), "{text}");
    }
}

#[test]
fn a_resource_path_that_would_be_read_as_markup_is_quoted_as_text() {
    let marker = skill_file_blocked_marker("a\"/><injected>", 20, commanded(4));
    assert!(marker.contains("a&quot;/&gt;&lt;injected&gt;"), "{marker}");
    assert!(!marker.contains("<injected>"), "{marker}");
}

#[test]
fn a_limit_that_was_turned_off_still_reports_the_ceiling_it_fell_back_to() {
    let off = Resolved {
        limit: Limit::Off,
        source: LimitSource::UserWorkspace,
    };
    let marker = skill_file_blocked_marker("assets/plan.md", 9000, off);
    assert!(
        marker.contains(&format!("effective_bytes=\"{}\"", off.effective_bytes())),
        "{marker}"
    );
    assert!(marker.contains("source=\"workspace settings\""), "{marker}");
}
