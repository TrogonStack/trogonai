#![allow(clippy::expect_used)]

//! What a mutation would leave behind, and what it refuses to leave behind.

use trogonai_harness_contracts::mutation::{MutationInput, Preimage, TextReplacement};
use trogonai_harness_text::{PathTail, PreviewOp};
use trogonai_harness_tooling::{MAX_CONTENT_BYTES, MAX_TOTAL_CONTENT_BYTES, MutationChange};
use trogonai_harness_types::ContentHash;

fn present(content: &str) -> Preimage<String> {
    Preimage::Present {
        content: content.to_owned(),
        content_hash: ContentHash::of(content.as_bytes()),
    }
}

fn write(content: &str) -> MutationInput {
    MutationInput::Write {
        path: "notes.txt".to_owned(),
        content: content.to_owned(),
    }
}

fn edit(old_string: &str, new_string: &str) -> MutationInput {
    MutationInput::edit("notes.txt".to_owned(), old_string.to_owned(), new_string.to_owned())
}

fn edits(pairs: &[(&str, &str)]) -> MutationInput {
    MutationInput::Edit {
        path: "notes.txt".to_owned(),
        edits: pairs
            .iter()
            .map(|(old_string, new_string)| TextReplacement {
                old_string: (*old_string).to_owned(),
                new_string: (*new_string).to_owned(),
            })
            .collect(),
    }
}

fn changed(input: &MutationInput, preimage: Preimage<String>) -> MutationChange {
    MutationChange::derive(input, preimage).expect("the change is one that can be prepared")
}

fn refusal(input: &MutationInput, preimage: Preimage<String>) -> String {
    MutationChange::derive(input, preimage)
        .expect_err("the change cannot be prepared")
        .message()
        .to_owned()
}

fn display_path() -> PathTail {
    PathTail::encode(b"/w/notes.txt", 4096).expect("the path has a final component")
}

#[test]
fn writing_a_file_leaves_exactly_what_the_call_asked_for() {
    let change = changed(&write("after\n"), present("before\n"));

    assert_eq!(change.before_content(), "before\n");
    assert_eq!(change.after_content(), "after\n");
}

#[test]
fn writing_to_nothing_leaves_the_file_the_call_asked_for() {
    let change = changed(&write("first\n"), Preimage::Absent);

    assert_eq!(change.before_content(), "");
    assert_eq!(change.after_content(), "first\n");
}

#[test]
fn an_edit_puts_the_new_text_where_the_old_text_was() {
    let change = changed(&edit("middle", "centre"), present("top\nmiddle\nend\n"));

    assert_eq!(change.after_content(), "top\ncentre\nend\n");
}

#[test]
fn an_edit_whose_two_strings_are_the_same_is_a_call_the_model_is_told_to_fix() {
    let message = refusal(&edit("same", "same"), present("same\n"));

    assert_eq!(message, "edit_file failed: old_string and new_string are identical");
}

#[test]
fn an_edit_to_a_file_that_is_no_longer_there_is_refused_as_a_changed_identity() {
    let message = refusal(&edit("old", "new"), Preimage::Absent);

    assert_eq!(
        message,
        "file mutation preparation failed: approved filesystem identity changed"
    );
}

#[test]
fn an_edit_whose_text_is_not_in_the_file_says_so() {
    let message = refusal(&edit("missing", "new"), present("nothing like it\n"));

    assert_eq!(message, "edit_file failed: old_string not found in file");
}

#[test]
fn an_edit_whose_text_appears_more_than_once_asks_for_more_context() {
    let message = refusal(&edit("line", "row"), present("line\nline\nline\n"));

    assert_eq!(
        message,
        "edit_file failed: old_string is not unique (found 3 occurrences), provide more context"
    );
}

#[test]
fn an_edit_counts_the_occurrences_it_could_replace_rather_than_the_ones_that_overlap() {
    let message = refusal(&edit("aa", "b"), present("aaaa"));

    assert_eq!(
        message,
        "edit_file failed: old_string is not unique (found 2 occurrences), provide more context"
    );
}

#[test]
fn an_edit_with_no_text_to_find_is_not_an_insertion_at_the_front() {
    let message = refusal(&edit("", "new"), present("unchanged\n"));

    assert_eq!(message, "edit_file failed: old_string not found in file");
}

#[test]
fn an_edit_that_would_grow_the_file_past_the_ceiling_is_refused() {
    let before = format!("{}ZZZZZZZZ", "x".repeat(MAX_CONTENT_BYTES - 8));
    let replacement = "y".repeat(16);

    let message = refusal(&edit("ZZZZZZZZ", &replacement), present(&before));

    assert_eq!(
        message,
        "edit_file failed: postimage exceeds the 16 MiB preparation limit"
    );
}

#[test]
fn an_edit_that_stays_under_the_ceiling_is_prepared() {
    let before = format!("{}ZZZZZZZZ", "x".repeat(MAX_CONTENT_BYTES - 8));

    let change = changed(&edit("ZZZZZZZZ", "yyyyyyyy"), present(&before));

    assert_eq!(change.after_content().len(), MAX_CONTENT_BYTES);
}

#[test]
fn a_step_past_the_ceiling_that_a_later_edit_takes_back_is_prepared() {
    let before = format!("{}ZZZZZZZZ", "x".repeat(MAX_CONTENT_BYTES - 8));
    let grown = "y".repeat(16);

    let change = changed(&edits(&[("ZZZZZZZZ", &grown), (&grown, "yyyyyyyy")]), present(&before));

    assert_eq!(change.after_content().len(), MAX_CONTENT_BYTES);
}

#[test]
fn a_before_and_after_that_together_pass_the_proof_ceiling_are_refused() {
    let before = "x".repeat(MAX_CONTENT_BYTES);
    let after = "y".repeat(MAX_TOTAL_CONTENT_BYTES - MAX_CONTENT_BYTES + 1);

    let message = refusal(&write(&after), present(&before));

    assert_eq!(
        message,
        "file mutation preparation failed: content proof exceeds the 32 MiB preparation limit"
    );
}

#[test]
fn writing_back_what_the_file_already_holds_changes_nothing() {
    let change = changed(&write("same\n"), present("same\n"));

    assert!(change.is_noop());
}

#[test]
fn creating_an_empty_file_is_a_change_even_though_it_writes_nothing() {
    let change = changed(&write(""), Preimage::Absent);

    assert!(!change.is_noop());
}

#[test]
fn the_preview_shows_the_lines_that_changed_and_counts_the_ones_it_does_not() {
    let before = (1..=40).map(|line| format!("line {line}\n")).collect::<String>();
    let after = before.replace("line 7\n", "line seven\n");
    let change = changed(&write(&after), present(&before));

    let preview = change.preview(&display_path()).expect("the change fits a preview");

    assert_eq!(preview.summary().additions, 1);
    assert_eq!(preview.summary().deletions, 1);
    assert!(
        preview
            .lines()
            .iter()
            .any(|line| line.op() == PreviewOp::Addition && line.text() == "line seven")
    );
    assert!(
        preview
            .lines()
            .iter()
            .any(|line| line.op() == PreviewOp::Deletion && line.text() == "line 7")
    );
}

#[test]
fn a_change_that_changes_no_content_says_so_rather_than_showing_nothing() {
    let change = changed(&write("same\n"), present("same\n"));

    let preview = change.preview(&display_path()).expect("the change fits a preview");

    assert_eq!(preview.lines().len(), 1);
    assert_eq!(preview.lines()[0].op(), PreviewOp::Notice);
    assert_eq!(preview.lines()[0].text(), "no content changes");
}

#[test]
fn a_new_file_with_nothing_in_it_says_it_is_empty() {
    let change = changed(&write(""), Preimage::Absent);

    let preview = change.preview(&display_path()).expect("the change fits a preview");

    assert_eq!(preview.lines()[0].op(), PreviewOp::Notice);
    assert_eq!(preview.lines()[0].text(), "empty file");
}

#[test]
fn the_preview_shows_the_path_it_was_given() {
    let change = changed(&write("after\n"), present("before\n"));

    let preview = change.preview(&display_path()).expect("the change fits a preview");

    assert_eq!(preview.path().as_str(), "/w/notes.txt");
    assert_eq!(preview.path().basename_start(), "/w/".len());
}

#[test]
fn a_prepared_change_carries_the_texts_its_preview_and_review_were_built_from() {
    let change = changed(&edit("middle", "centre"), present("top\nmiddle\nend\n"));

    let content = change
        .prepared_content(&display_path())
        .expect("the change fits a prepared mutation");

    assert_eq!(content.after_content, "top\ncentre\nend\n");
    assert_eq!(
        content.preimage,
        Preimage::Present {
            content: "top\nmiddle\nend\n",
            content_hash: ContentHash::of(b"top\nmiddle\nend\n"),
        }
    );
    assert_eq!(content.preview.summary().additions, 1);
    assert_eq!(content.review.additions(), 1);
    assert!(!content.review.viewport(0, 8).rows().is_empty());
}

#[test]
fn several_edits_land_in_order_each_on_what_the_one_before_left() {
    let change = changed(
        &edits(&[("alpha", "beta"), ("beta\nmiddle", "beta\ncentre"), ("end", "finish")]),
        present("alpha\nmiddle\nend\n"),
    );

    assert_eq!(change.after_content(), "beta\ncentre\nfinish\n");
}

#[test]
fn one_edit_that_does_not_apply_refuses_the_whole_call_and_names_itself() {
    let message = refusal(
        &edits(&[("alpha", "beta"), ("missing", "found"), ("end", "finish")]),
        present("alpha\nend\n"),
    );

    assert_eq!(
        message,
        "edit_file failed: edits[1]: old_string not found in file; no edits were applied"
    );
}

#[test]
fn an_edit_made_ambiguous_by_an_earlier_one_is_refused_by_position() {
    let message = refusal(&edits(&[("one", "two"), ("two", "three")]), present("one two\n"));

    assert_eq!(
        message,
        "edit_file failed: edits[1]: old_string is not unique (found 2 occurrences), provide more context; no edits were applied"
    );
}

#[test]
fn an_identical_pair_among_several_edits_is_named_before_the_file_is_read() {
    let message = refusal(&edits(&[("a", "b"), ("same", "same")]), Preimage::Absent);

    assert_eq!(
        message,
        "edit_file failed: edits[1]: old_string and new_string are identical; no edits were applied"
    );
}
