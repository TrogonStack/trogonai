use trogonai_harness_session::project_transcripts::{TranscriptEntry, TranscriptTurn};
use trogonai_harness_types::{SessionId, UnixMillis};

use super::*;

fn entry(speaker: Speaker, text: &str) -> TranscriptEntry {
    TranscriptEntry {
        speaker,
        text: text.to_owned(),
    }
}

fn turn(entries: Vec<TranscriptEntry>) -> TranscriptTurn {
    TranscriptTurn {
        entries,
        cut_off: false,
    }
}

fn said(words: &str) -> TranscriptTurn {
    turn(vec![entry(Speaker::User, words)])
}

fn session(id: &str, turns: Vec<TranscriptTurn>) -> ProjectTranscript {
    ProjectTranscript {
        id: SessionId::new(id).expect("a session name"),
        created_at: UnixMillis::new(1),
        updated_at: UnixMillis::new(1),
        turns,
    }
}

fn pending_ids<'a>(pending: &[Pending<'a>]) -> Vec<(&'a str, usize)> {
    pending
        .iter()
        .map(|pending| (pending.session.id.as_str(), pending.from))
        .collect()
}

#[test]
fn the_record_of_checked_sessions_reads_back_what_it_wrote_and_skips_lines_it_cannot_read() {
    let record = Reviewed::parse("a 2 0f1e 5\nnot-a-record\nb x 9a 5\nd 1 9a\n\nc 1 9a 7\ne 1 9a 7 more\nf 3 7b x\n");

    assert_eq!(record.render(), "a 2 0f1e 5\nc 1 9a 7\n");
    assert_eq!(Reviewed::parse(&record.render()), record);
}

#[test]
fn only_sessions_with_turns_not_yet_checked_are_reviewed_from_their_first_unchecked_turn() {
    let earlier = [
        session("checked", vec![said("one")]),
        session("grew", vec![said("one"), said("two"), said("three")]),
        session("new", vec![said("one")]),
    ];
    let one = turns_digest(&[said("one")]);
    let reviewed = Reviewed::parse(&format!("checked 1 {one} 1\ngrew 1 {one} 1\n"));

    assert_eq!(pending_ids(&reviewed.pending(&earlier)), [("grew", 1), ("new", 0)]);
}

#[test]
fn a_session_whose_checked_turns_were_compacted_away_is_checked_again_in_full() {
    let mut reviewed = Reviewed::default();
    let before = [session("a", vec![said("one"), said("two"), said("three")])];
    reviewed.record(&before);
    let compacted = [session(
        "a",
        vec![turn(vec![entry(Speaker::Summary, "one, two, three")]), said("four")],
    )];

    assert_eq!(pending_ids(&reviewed.pending(&compacted)), [("a", 0)]);
}

#[test]
fn a_later_turn_repeating_the_last_checked_one_does_not_hide_the_turns_between() {
    let mut reviewed = Reviewed::default();
    let before = [session("a", vec![said("ok")])];
    reviewed.record(&before);
    let grown = [session("a", vec![said("ok"), said("never use legacy/"), said("ok")])];

    assert_eq!(pending_ids(&reviewed.pending(&grown)), [("a", 1)]);
}

#[test]
fn recording_a_review_leaves_nothing_pending_until_a_session_gains_turns() {
    let earlier = [session("a", vec![said("one")]), session("b", vec![said("one")])];
    let mut reviewed = Reviewed::default();
    reviewed.record(&earlier);

    assert!(reviewed.pending(&earlier).is_empty());
    assert!(
        !reviewed.record(&earlier),
        "recording the same sessions again changes nothing"
    );
    let grown = [session("a", vec![said("one"), said("two")])];
    assert_eq!(pending_ids(&reviewed.pending(&grown)), [("a", 1)]);
}

#[test]
fn the_review_is_shown_what_the_user_said_and_the_calls_made_but_not_what_tools_answered() {
    let earlier = [session(
        "s1",
        vec![
            said("earlier turn, already checked"),
            TranscriptTurn {
                entries: vec![
                    entry(Speaker::User, "use spaces, never tabs"),
                    entry(Speaker::ToolCall("write_file".into()), r#"{"path":"a.rs"}"#),
                    entry(Speaker::ToolResult("write_file".into()), "SECRET TOOL OUTPUT"),
                    entry(Speaker::Assistant, "done"),
                ],
                cut_off: true,
            },
        ],
    )];
    let pending = [Pending {
        session: &earlier[0],
        from: 1,
    }];

    let shown = shown_sessions(&pending);

    assert_eq!(
        shown,
        "## Session s1\nUser: use spaces, never tabs\nCalled write_file: {\"path\":\"a.rs\"}\nAgent: done\n\
         (the session ended during this turn)\n\n"
    );
}

#[test]
fn sessions_too_long_to_show_keep_the_users_words_of_the_newest_ones() {
    let noise = "x".repeat(CALL_LIMIT_BYTES);
    let busy = |words: &str| {
        turn(vec![
            entry(Speaker::User, words),
            entry(Speaker::ToolCall("shell".into()), &noise),
        ])
    };
    let long_words = "w".repeat(USER_WORDS_LIMIT_BYTES / 2);
    let earlier: Vec<ProjectTranscript> = (0..40)
        .map(|index| {
            session(
                &format!("s{index}"),
                vec![busy(&format!("rule {index}")), busy(&long_words)],
            )
        })
        .collect();
    let pending: Vec<Pending<'_>> = earlier.iter().map(|session| Pending { session, from: 0 }).collect();

    let shown = shown_sessions(&pending);

    assert!(shown.len() <= TRANSCRIPT_LIMIT_BYTES + 64, "{}", shown.len());
    assert!(shown.starts_with('['), "the cut is marked");
    assert!(
        shown.contains("User: rule 39\nCalled shell\n"),
        "the newest keeps the user's words"
    );
    assert!(!shown.contains("User: rule 0\n"), "the oldest goes first");
    assert!(
        !shown.contains(&noise),
        "call arguments go before any of the user's words"
    );
}

#[test]
fn a_session_too_long_to_show_on_its_own_keeps_its_latest_words() {
    let earlier = [session(
        "long",
        (0..20)
            .map(|index| said(&format!("{index} {}", "w".repeat(USER_WORDS_LIMIT_BYTES))))
            .collect(),
    )];
    let pending = [Pending {
        session: &earlier[0],
        from: 0,
    }];

    let shown = shown_sessions(&pending);

    assert!(shown.len() <= TRANSCRIPT_LIMIT_BYTES);
    assert!(shown.contains("User: 19 "));
    assert!(!shown.contains("User: 0 "));
}

#[test]
fn the_request_carries_the_notes_and_the_sessions_and_offers_no_tools() {
    let model = ModelId::new("m").expect("a model");
    let request = review_request(model, ProviderOptions::default(), "", "## Session s1\nUser: hi\n");

    assert!(request.tools.is_empty());
    assert_eq!(request.tool_choice, ToolChoice::None);
    let asked = request.messages[1].content().expect("the question");
    assert!(asked.contains(":\n(none yet)\n"), "{asked}");
    assert!(asked.ends_with("## Session s1\nUser: hi\n"), "{asked}");
    assert!(
        request.messages[0]
            .content()
            .is_some_and(|instructions| instructions.contains("The user's own words outrank the notes"))
    );
}

#[test]
fn an_answer_is_taken_as_the_notes_without_a_code_fence_around_it() {
    assert_eq!(notes_from_answer("  use spaces\n").as_deref(), Some("use spaces\n"));
    assert_eq!(
        notes_from_answer("```markdown\nuse spaces\nexit 3\n```").as_deref(),
        Some("use spaces\nexit 3\n")
    );
}

#[test]
fn an_empty_or_overlong_answer_is_not_taken_as_the_notes() {
    assert_eq!(notes_from_answer(" \n"), None);
    assert_eq!(notes_from_answer("```\n```"), None);
    assert_eq!(notes_from_answer(&"n".repeat(NOTES_LIMIT_BYTES + 1)), None);
}

#[test]
fn notes_taken_from_an_answer_always_fit_what_the_next_review_reads() {
    let longest = notes_from_answer(&"n".repeat(NOTES_LIMIT_BYTES - 1)).expect("notes");

    assert_eq!(longest.len(), NOTES_LIMIT_BYTES);
    assert_eq!(notes_from_answer(&"n".repeat(NOTES_LIMIT_BYTES)), None);
}
