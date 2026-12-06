//! Team filtering retains eligible order and literal preference.
use trogonai_harness_auth::{
    picker::{Choice, PickerStage, PickerView},
    sign_in::Team,
};

#[test]
fn team_count_and_selection_share_abbreviated_matches_and_literal_floor() {
    let teams = [
        Team::new("a", "great-project-team", "Great Project Team"),
        Team::new("b", "gpt", "GPT"),
        Team::new("c", "gpt-next", "GPT Next"),
    ];
    let view = PickerView {
        active: true,
        stage: PickerStage::ChangeTeam,
        teams: &teams,
        team_query: "gpt",
        ..PickerView::default()
    };
    assert_eq!(view.choice_count(), 2);
    assert_eq!(view.choice_at(0), Some(Choice::Team(1)));
    assert_eq!(view.choice_at(1), Some(Choice::Team(2)));
    let fuzzy = PickerView {
        team_query: "grpt",
        ..view
    };
    assert_eq!(fuzzy.choice_at(0), Some(Choice::Team(0)));
}
