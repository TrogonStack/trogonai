use super::*;

#[test]
fn nothing_typed_ranks_nothing() {
    assert_eq!(fuzzy_model_score("anthropic/claude-opus-4", ""), 0);
    assert_eq!(fuzzy_model_score("", "opus"), 0);
}

#[test]
fn typing_the_start_of_an_id_beats_typing_something_from_its_middle() {
    let leading = fuzzy_model_score("anthropic/claude-opus-4", "anthropic");
    let buried = fuzzy_model_score("anthropic/claude-opus-4", "claude");
    assert!(leading > buried, "{leading} should beat {buried}");
}

#[test]
fn typing_a_models_own_name_beats_typing_something_from_its_middle() {
    let named = fuzzy_model_score("anthropic/opus", "opus");
    let buried = fuzzy_model_score("anthropic/claude-opus-4", "opus");
    assert!(named > buried, "{named} should beat {buried}");
}

#[test]
fn a_longer_thing_typed_ranks_above_a_shorter_one_that_matches_the_same_way() {
    let longer = fuzzy_model_score("anthropic/claude-opus-4", "claude-opus");
    let shorter = fuzzy_model_score("anthropic/claude-opus-4", "claude");
    assert!(longer > shorter, "{longer} should beat {shorter}");
}

#[test]
fn what_was_typed_is_matched_whatever_case_it_was_typed_in() {
    assert_eq!(
        fuzzy_model_score("anthropic/claude-opus-4", "CLAUDE"),
        fuzzy_model_score("anthropic/claude-opus-4", "claude")
    );
}

#[test]
fn every_piece_of_what_was_typed_appearing_beats_only_some_of_it_appearing() {
    let all = fuzzy_model_score("anthropic/claude-opus-4", "anthropic opus");
    let some = fuzzy_model_score("openai/gpt-5", "anthropic opus");
    assert!(all > some, "{all} should beat {some}");
    assert_eq!(some, 0);
}

#[test]
fn one_piece_of_what_was_typed_appearing_still_ranks_above_nothing() {
    let partial = fuzzy_model_score("anthropic/claude-opus-4", "anthropic zzzz");
    assert_eq!(partial, 20);
}

#[test]
fn letters_typed_in_order_rank_above_letters_that_are_merely_present() {
    let ordered = fuzzy_model_score("anthropic/claude-opus-4", "acop");
    assert!(ordered >= 40, "{ordered} should be a subsequence match");
    assert_eq!(fuzzy_model_score("anthropic/claude-opus-4", "zzzz"), 0);
}

#[test]
fn a_query_is_broken_apart_at_spaces_slashes_dashes_and_underscores() {
    assert_eq!(
        split_query_tokens(" anthropic/claude-opus_4 "),
        vec!["anthropic", "claude", "opus", "4"]
    );
    assert!(split_query_tokens("---").is_empty());
    assert!(is_splitter('/'));
    assert!(!is_splitter('.'));
}

#[test]
fn a_query_nobody_meant_is_only_looked_at_so_far() {
    let query = "a b c d e f g h i j k l m n o p q r s t";
    assert_eq!(split_query_tokens(query).len(), MAX_QUERY_TOKENS);
}
