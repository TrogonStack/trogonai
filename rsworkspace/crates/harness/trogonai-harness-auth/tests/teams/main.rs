//! Reading a team list, and reading the answer to the question it raises.

use trogonai_harness_auth::{TeamAnswer, TeamChoice, default_team_index, parse_teams, team_answer, team_choice};

fn named(slugs: &[&str]) -> Vec<trogonai_harness_auth::Team> {
    slugs
        .iter()
        .map(|slug| trogonai_harness_auth::Team::new(format!("team_{slug}"), *slug, *slug))
        .collect()
}

#[test]
fn a_team_is_read_by_the_three_names_it_goes_by() {
    let teams = parse_teams(r#"{"teams":[{"id":"team_abc","slug":"acme","name":"Acme Inc"}]}"#).unwrap();

    assert_eq!(teams.len(), 1);
    assert_eq!(teams[0].id(), "team_abc");
    assert_eq!(teams[0].slug(), "acme");
    assert_eq!(teams[0].name(), "Acme Inc");
}

#[test]
fn a_team_that_was_never_named_is_shown_by_what_it_is_addressed_as() {
    let teams = parse_teams(r#"{"teams":[{"id":"team_abc","slug":"acme"}]}"#).unwrap();

    assert_eq!(teams[0].name(), "acme");
}

#[test]
fn a_team_whose_name_was_cleared_is_shown_by_what_it_is_addressed_as() {
    let teams = parse_teams(r#"{"teams":[{"id":"team_abc","slug":"acme","name":""}]}"#).unwrap();

    assert_eq!(teams[0].name(), "acme");
}

#[test]
fn a_team_named_by_something_that_is_not_text_is_shown_by_its_slug() {
    let teams = parse_teams(r#"{"teams":[{"id":"team_abc","slug":"acme","name":7}]}"#).unwrap();

    assert_eq!(teams[0].name(), "acme");
}

#[test]
fn a_team_trogonai_cannot_address_does_not_cost_the_account_the_rest_of_its_teams() {
    let teams = parse_teams(r#"{"teams":[{"id":"team_abc"},{"slug":"orphan"},"nonsense",{"id":"team_x","slug":"x"}]}"#)
        .unwrap();

    assert_eq!(teams.len(), 1);
    assert_eq!(teams[0].slug(), "x");
}

#[test]
fn an_account_that_reaches_no_team_reads_as_an_empty_list_and_not_a_failure() {
    assert_eq!(parse_teams(r#"{"teams":[]}"#).unwrap(), Vec::new());
}

#[test]
fn a_body_that_is_not_a_list_of_teams_is_refused() {
    assert!(parse_teams(r#"{"teams":{}}"#).is_err());
    assert!(parse_teams(r#"{"error":"nope"}"#).is_err());
    assert!(parse_teams("[]").is_err());
    assert!(parse_teams("not json at all").is_err());
}

#[test]
fn a_session_that_already_names_a_team_is_asked_starting_from_that_team() {
    let teams = named(&["one", "two", "three"]);

    assert_eq!(default_team_index(&teams, Some("three")), 2);
    assert_eq!(default_team_index(&teams, Some("team_two")), 1);
}

#[test]
fn a_session_naming_a_team_the_account_no_longer_reaches_is_asked_from_the_top() {
    let teams = named(&["one", "two"]);

    assert_eq!(default_team_index(&teams, Some("gone")), 0);
}

#[test]
fn a_session_naming_no_team_is_asked_from_the_top() {
    assert_eq!(default_team_index(&named(&["one", "two"]), None), 0);
}

#[test]
fn an_account_with_nothing_to_choose_between_is_not_asked() {
    assert_eq!(team_choice(&named(&[]), None), TeamChoice::Nothing);
}

#[test]
fn an_account_that_reaches_one_team_is_not_asked_which() {
    assert_eq!(team_choice(&named(&["only"]), None), TeamChoice::Only(0));
}

#[test]
fn an_account_that_reaches_several_is_asked_starting_from_the_one_it_is_in() {
    let teams = named(&["one", "two", "three"]);

    assert_eq!(team_choice(&teams, Some("two")), TeamChoice::Ask(1));
}

#[test]
fn an_account_that_reaches_one_team_is_not_asked_even_about_a_different_one() {
    let teams = named(&["only"]);

    assert_eq!(team_choice(&teams, Some("somewhere-else")), TeamChoice::Only(0));
}

#[test]
fn a_person_who_typed_nothing_takes_the_team_they_were_offered() {
    assert_eq!(team_answer("", 3), TeamAnswer::Offered);
    assert_eq!(team_answer("  \t\r\n", 3), TeamAnswer::Offered);
}

#[test]
fn a_list_numbered_from_one_answers_with_the_row_it_printed() {
    assert_eq!(team_answer("1", 3), TeamAnswer::Chosen(0));
    assert_eq!(team_answer("3", 3), TeamAnswer::Chosen(2));
}

#[test]
fn a_number_typed_with_the_newline_it_arrived_on_is_still_that_number() {
    assert_eq!(team_answer("  2 \r\n", 3), TeamAnswer::Chosen(1));
}

#[test]
fn a_number_that_is_not_on_the_list_leaves_the_question_standing() {
    assert_eq!(team_answer("0", 3), TeamAnswer::NotOnTheList);
    assert_eq!(team_answer("4", 3), TeamAnswer::NotOnTheList);
}

#[test]
fn something_that_is_not_a_number_leaves_the_question_standing() {
    assert_eq!(team_answer("acme", 3), TeamAnswer::NotOnTheList);
    assert_eq!(team_answer("2nd", 3), TeamAnswer::NotOnTheList);
    assert_eq!(team_answer("-1", 3), TeamAnswer::NotOnTheList);
}

#[test]
fn a_number_signed_the_way_no_list_prints_it_is_not_a_row() {
    assert_eq!(team_answer("+2", 3), TeamAnswer::NotOnTheList);
}

#[test]
fn a_number_too_large_to_count_to_is_not_on_any_list() {
    assert_eq!(team_answer("99999999999999999999999999", 3), TeamAnswer::NotOnTheList);
}

mod choosing_tests;

mod fetching_tests;
