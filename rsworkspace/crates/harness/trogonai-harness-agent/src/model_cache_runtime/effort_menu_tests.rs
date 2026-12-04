use super::*;

#[test]
fn current_model_effort_replaces_staged_model_authority_and_wraps_independently() {
    let mut menu = ModelMenu::default();
    let current = ModelId::new("vendor/current").unwrap();
    let high: ReasoningEffort = "high".parse().unwrap();
    menu.open_effort(
        current.clone(),
        vec![ReasoningEffort::Auto, high.clone(), "future-tier".parse().unwrap()],
        high.clone(),
        false,
    );
    assert_eq!(menu.options_view().unwrap().selected_index, 1);
    assert_eq!(menu.options_view().unwrap().current, Some("high"));
    assert!(!menu.step_back());
    menu.move_visible_items(MenuStep::Next, 1);
    assert_eq!(menu.options_view().unwrap().selected_index, 2);
    assert_eq!(menu.options_view().unwrap().current, Some("high"));
    menu.move_visible_items(MenuStep::Next, 1);
    assert_eq!(
        menu.accept(),
        ModelMenuStep::Chosen(ModelMenuChoice::EffortOnly {
            model: current,
            effort: ReasoningEffort::Auto
        })
    );
    menu.set_query("future");
    assert_eq!(menu.options_view().unwrap().labels, ["future-tier"]);
}
