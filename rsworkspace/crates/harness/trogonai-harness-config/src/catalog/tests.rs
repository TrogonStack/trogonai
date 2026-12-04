use super::*;

fn configured() -> Snapshot {
    Snapshot {
        model: Some(ModelId::new("zai/glm-5.2").expect("non-empty")),
        fast_mode: true,
        statusline_context: true,
        ..Snapshot::default()
    }
}

fn effort(name: &str) -> ReasoningEffort {
    name.parse().expect("a named effort")
}

#[test]
fn every_setting_is_listed_under_exactly_one_group() {
    let snapshot = configured();
    assert_eq!(filtered_count(&snapshot, Category::All, ""), 14);
    assert_eq!(filtered_count(&snapshot, Category::Interface, ""), 6);
    assert_eq!(filtered_count(&snapshot, Category::Agent, ""), 5);
    assert_eq!(filtered_count(&snapshot, Category::Notifications, ""), 1);
    assert_eq!(filtered_count(&snapshot, Category::Advanced, ""), 2);

    let grouped: usize = Category::ALL
        .into_iter()
        .filter(|category| *category != Category::All)
        .map(|category| filtered_count(&snapshot, category, ""))
        .sum();
    assert_eq!(grouped, SettingId::ALL.len());
}

#[test]
fn a_setting_is_found_by_what_it_is_set_to() {
    let snapshot = configured();
    let model = item_at(&snapshot, Category::All, "glm 5.2", 0).expect("the model row");
    assert_eq!(model.id, SettingId::Model);
    assert_eq!(model.value, "zai/glm-5.2");
}

#[test]
fn a_setting_is_found_by_words_from_its_name_and_description() {
    let snapshot = configured();
    let startup = item_at(&snapshot, Category::All, "restore startup", 0).expect("the scrollback row");
    assert_eq!(startup.id, SettingId::StartupScrollback);
    assert_eq!(startup.value, "on");
    assert_eq!(item_at(&snapshot, Category::All, "missing preference", 0), None);
}

#[test]
fn a_setting_is_found_by_the_key_it_is_stored_under() {
    let snapshot = Snapshot::default();
    let stored = item_at(&snapshot, Category::All, "collapse_tool_calls", 0).expect("the row");
    assert_eq!(stored.id, SettingId::CollapseToolCalls);
    assert_eq!(stored.label, "Collapse tool calls");
}

#[test]
fn every_word_of_a_search_has_to_match_something() {
    let snapshot = Snapshot::default();
    assert_eq!(filtered_count(&snapshot, Category::All, "status line"), 4);
    assert_eq!(filtered_count(&snapshot, Category::All, "status line nonsense"), 0);
}

#[test]
fn a_row_reads_the_same_as_the_setting_it_stands_for() {
    let snapshot = configured();
    for (index, id) in SettingId::ALL.into_iter().enumerate() {
        let item = item_at(&snapshot, Category::All, "", index).expect("a row");
        assert_eq!(item.id, id);
        assert_eq!(item.label, id.spec().label);
        assert_eq!(item.category, id.spec().category);
        assert_eq!(item.value, snapshot.value(id));
    }
    assert_eq!(item_at(&snapshot, Category::All, "", 14), None);
}

#[test]
fn a_spec_is_found_for_every_setting_without_a_search() {
    for id in SettingId::ALL {
        assert_eq!(id.spec().id, id, "the spec table is in setting order");
    }
}

#[test]
fn a_setting_with_two_states_offers_both_in_a_fixed_order() {
    let snapshot = Snapshot::default();
    assert_eq!(option_count(&snapshot, SettingId::SoundLevel), 3);
    assert_eq!(
        option_at(&snapshot, SettingId::SoundLevel, 0),
        Some(Change::SoundLevel(SoundLevel::Off))
    );
    assert_eq!(
        option_at(&snapshot, SettingId::SoundLevel, 1),
        Some(Change::SoundLevel(SoundLevel::On))
    );
    assert_eq!(selected_option_index(&snapshot, SettingId::SoundLevel), Some(1));
    assert_eq!(option_at(&snapshot, SettingId::SoundLevel, 3), None);
}

#[test]
fn a_toggle_offers_off_before_on() {
    let snapshot = Snapshot::default();
    assert_eq!(option_count(&snapshot, SettingId::SlashMenuCategories), 2);
    assert_eq!(
        option_at(&snapshot, SettingId::SlashMenuCategories, 0),
        Some(Change::SlashMenuCategories(false))
    );
    assert_eq!(
        option_at(&snapshot, SettingId::SlashMenuCategories, 1),
        Some(Change::SlashMenuCategories(true))
    );
    assert_eq!(
        selected_option_index(&snapshot, SettingId::SlashMenuCategories),
        Some(1)
    );
}

#[test]
fn the_model_is_chosen_from_a_catalog_rather_than_stepped_through() {
    let snapshot = configured();
    assert_eq!(option_count(&snapshot, SettingId::Model), 0);
    assert_eq!(option_at(&snapshot, SettingId::Model, 0), None);
    assert_eq!(cycled(&snapshot, SettingId::Model, MenuStep::Next), None);
}

#[test]
fn effort_offers_the_automatic_level_before_the_ones_the_model_named() {
    let snapshot = Snapshot {
        effort: effort("future-tier"),
        reasoning_efforts: vec![effort("future-tier"), effort("high")],
        ..configured()
    };
    assert_eq!(option_count(&snapshot, SettingId::Effort), 3);
    assert_eq!(
        option_at(&snapshot, SettingId::Effort, 0),
        Some(Change::Effort(ReasoningEffort::Auto))
    );
    assert_eq!(
        option_at(&snapshot, SettingId::Effort, 1).as_ref().map(Change::value),
        Some("future-tier")
    );
    assert_eq!(
        option_at(&snapshot, SettingId::Effort, 2).as_ref().map(Change::value),
        Some("high")
    );
    assert_eq!(selected_option_index(&snapshot, SettingId::Effort), Some(1));
}

#[test]
fn a_model_that_names_no_levels_has_no_effort_to_step() {
    let snapshot = Snapshot::default();
    assert_eq!(option_count(&snapshot, SettingId::Effort), 0);
    assert_eq!(cycled(&snapshot, SettingId::Effort, MenuStep::Next), None);
}

#[test]
fn an_effort_the_model_stopped_naming_is_still_steppable() {
    let snapshot = Snapshot {
        effort: effort("high"),
        ..Snapshot::default()
    };
    assert_eq!(
        option_count(&snapshot, SettingId::Effort),
        1,
        "the automatic level is the only way back"
    );
    assert_eq!(selected_option_index(&snapshot, SettingId::Effort), None);
    assert_eq!(
        cycled(&snapshot, SettingId::Effort, MenuStep::Next),
        Some(Change::Effort(ReasoningEffort::Auto))
    );
}

#[test]
fn fast_mode_is_offered_only_where_it_means_something() {
    let unsupported = Snapshot::default();
    assert_eq!(option_count(&unsupported, SettingId::FastMode), 0);

    let supported = Snapshot {
        supports_fast_mode: true,
        ..Snapshot::default()
    };
    assert_eq!(option_count(&supported, SettingId::FastMode), 2);

    let left_on = Snapshot {
        fast_mode: true,
        ..Snapshot::default()
    };
    assert_eq!(
        option_count(&left_on, SettingId::FastMode),
        2,
        "a setting already on has to be turnable off"
    );
}

#[test]
fn a_value_nobody_offers_steps_from_the_first_option() {
    let snapshot = Snapshot {
        sound_level: SoundLevel::Custom,
        ..Snapshot::default()
    };
    assert_eq!(selected_option_index(&snapshot, SettingId::SoundLevel), None);
    assert_eq!(
        cycled(&snapshot, SettingId::SoundLevel, MenuStep::Next),
        Some(Change::SoundLevel(SoundLevel::On)),
        "stepping from the first option lands on the second"
    );
}

#[test]
fn stepping_a_setting_wraps_in_both_directions() {
    let snapshot = Snapshot::default();
    assert_eq!(
        cycled(&snapshot, SettingId::SoundLevel, MenuStep::Previous),
        Some(Change::SoundLevel(SoundLevel::Off))
    );
    assert_eq!(
        cycled(&snapshot, SettingId::SoundLevel, MenuStep::Next),
        Some(Change::SoundLevel(SoundLevel::Max))
    );

    let max = Snapshot {
        sound_level: SoundLevel::Max,
        ..Snapshot::default()
    };
    assert_eq!(
        cycled(&max, SettingId::SoundLevel, MenuStep::Next),
        Some(Change::SoundLevel(SoundLevel::Off))
    );
}

#[test]
fn every_option_a_setting_offers_names_that_setting() {
    let snapshot = Snapshot {
        effort: effort("high"),
        reasoning_efforts: vec![effort("high")],
        supports_fast_mode: true,
        ..configured()
    };
    for id in SettingId::ALL {
        for (index, option) in options(&snapshot, id).into_iter().enumerate() {
            assert_eq!(option.setting(), id, "{} option {index}", id.key());
        }
    }
}

#[test]
fn a_setting_reads_back_the_value_a_step_set_it_to() {
    let snapshot = Snapshot::default();
    let Some(Change::PermissionMode(mode)) = cycled(&snapshot, SettingId::PermissionMode, MenuStep::Next) else {
        unreachable!("permission mode always has options");
    };
    let stepped = Snapshot {
        permission_mode: mode,
        ..Snapshot::default()
    };
    assert_eq!(selected_option_index(&stepped, SettingId::PermissionMode), Some(1));
    assert_eq!(stepped.value(SettingId::PermissionMode), "auto");
}

#[test]
fn a_model_nobody_chose_reads_as_nothing() {
    let snapshot = Snapshot::default();
    assert_eq!(snapshot.value(SettingId::Model), "");
}

#[test]
fn stepping_a_category_reaches_every_group_and_comes_back() {
    let mut category = Category::All;
    for expected in [
        Category::Interface,
        Category::Agent,
        Category::Notifications,
        Category::Advanced,
        Category::All,
    ] {
        category = category.stepped(MenuStep::Next);
        assert_eq!(category, expected);
    }
    assert_eq!(Category::All.stepped(MenuStep::Previous), Category::Advanced);
}
