use std::path::PathBuf;

use trogonai_harness_skills::skill::{Skill, SkillName};

use super::*;

fn skill(name: &str, description: &str, source: SkillSource) -> Skill {
    Skill::new(
        SkillName::new(name).expect("skill name"),
        description.to_owned(),
        PathBuf::from(format!("/tmp/{name}/SKILL.md")),
        source,
    )
}

#[test]
fn skills_menu_renders_source_tabs_and_single_line_results() {
    let theme = RenderTheme::default();
    let skills = [
        skill("managed", "Managed skill description.", SkillSource::GlobalTrogonai),
        skill("workspace", "Workspace skill description.", SkillSource::WorkspaceCodex),
    ];
    let projection = SkillsMenuProjection {
        active: true,
        items: &skills,
        selected_index: 1,
        ..SkillsMenuProjection::default()
    };
    let prepared = prepare_skills_menu(projection, 20).expect("prepared menu");
    assert_eq!(prepared.row_count(), 4);

    let header = compose_skills_menu_row(&theme, &prepared, 0, 120);
    assert!(header.contains("Skills 2"));
    assert!(header.contains("[All]"));
    assert!(header.contains("OpenCode"));

    let gap = compose_skills_menu_row(&theme, &prepared, 1, 120);
    assert!(gap.is_empty());

    let selected = compose_skills_menu_row(&theme, &prepared, 3, 120);
    assert!(selected.contains("workspace"));
    assert!(selected.contains("Codex · Workspace"));
    assert!(!selected.contains("/tmp/"));
    assert!(!selected.contains('●'));
    assert!(!selected.contains('○'));
    assert!(!selected.contains("Workspace skill description."));
}

#[test]
fn skills_menu_narrow_header_always_shows_the_active_source() {
    let theme = RenderTheme::default();
    let skills = [skill("managed", "description", SkillSource::GlobalTrogonai)];
    let projection = SkillsMenuProjection {
        active: true,
        items: &skills,
        source_filter: SourceFilter::Opencode,
        ..SkillsMenuProjection::default()
    };

    let prepared = prepare_skills_menu(projection, 3).expect("prepared menu");
    let header = compose_skills_menu_row(&theme, &prepared, 0, 32);
    assert!(header.contains("Source "));
    assert!(header.contains("[OpenCode]"));
    assert!(visible_width_ignoring_ansi(&header) <= 32);

    for width in [20_u16, 21] {
        let all_projection = SkillsMenuProjection {
            active: true,
            items: &skills,
            source_filter: SourceFilter::All,
            ..SkillsMenuProjection::default()
        };
        let all_prepared = prepare_skills_menu(all_projection, 3).expect("prepared menu");
        let all_header = compose_skills_menu_row(&theme, &all_prepared, 0, width);
        assert!(all_header.contains("[All]"));
        assert!(visible_width_ignoring_ansi(&all_header) <= usize::from(width));

        let trogonai_projection = SkillsMenuProjection {
            active: true,
            items: &skills,
            source_filter: SourceFilter::Trogonai,
            ..SkillsMenuProjection::default()
        };
        let trogonai_prepared = prepare_skills_menu(trogonai_projection, 3).expect("prepared menu");
        let trogonai_header = compose_skills_menu_row(&theme, &trogonai_prepared, 0, width);
        assert!(trogonai_header.contains("[Trogonai]"));
        assert!(visible_width_ignoring_ansi(&trogonai_header) <= usize::from(width));
    }
}

#[test]
fn skills_menu_navigation_budget_counts_whole_items() {
    let skills = [
        skill("one", "one", SkillSource::GlobalTrogonai),
        skill("two", "two", SkillSource::GlobalTrogonai),
        skill("three", "three", SkillSource::GlobalTrogonai),
        skill("four", "four", SkillSource::GlobalTrogonai),
    ];
    let projection = SkillsMenuProjection {
        active: true,
        items: &skills,
        ..SkillsMenuProjection::default()
    };

    assert_eq!(visible_navigation_rows_for_budget(projection, 10), 4);
}

#[test]
fn skills_menu_keeps_the_selected_whole_item_in_its_window() {
    let theme = RenderTheme::default();
    let skills = [
        skill("one", "one description", SkillSource::GlobalTrogonai),
        skill("two", "two description", SkillSource::GlobalTrogonai),
        skill("three", "three description", SkillSource::GlobalTrogonai),
    ];
    let projection = SkillsMenuProjection {
        active: true,
        items: &skills,
        selected_index: 2,
        window_start: 0,
        ..SkillsMenuProjection::default()
    };
    let prepared = prepare_skills_menu(projection, 8).expect("prepared menu");

    let title = compose_skills_menu_row(&theme, &prepared, 4, 80);
    assert!(title.contains("three"));
    assert!(!title.contains('●'));
}

#[test]
fn skills_menu_clips_long_names_with_a_unicode_ellipsis() {
    let theme = RenderTheme::default();
    let skills = [skill(
        "very-long-skill-name-that-will-not-fit",
        "A very long description.",
        SkillSource::GlobalTrogonai,
    )];
    let projection = SkillsMenuProjection {
        active: true,
        items: &skills,
        ..SkillsMenuProjection::default()
    };
    let prepared = prepare_skills_menu(projection, 8).expect("prepared menu");

    let title = compose_skills_menu_row(&theme, &prepared, 2, 24);
    assert!(title.contains('…'));
    assert!(!title.contains('\n'));
    assert!(visible_width_ignoring_ansi(&title) <= 24);
}

#[test]
fn skills_menu_empty_states_stay_compact_and_identify_the_source() {
    let theme = RenderTheme::default();
    let skills = [skill("managed", "", SkillSource::GlobalTrogonai)];
    let projection = SkillsMenuProjection {
        active: true,
        items: &skills,
        source_filter: SourceFilter::Codex,
        ..SkillsMenuProjection::default()
    };
    let prepared = prepare_skills_menu(projection, 20).expect("prepared menu");
    assert_eq!(prepared.row_count(), 3);

    let empty = compose_skills_menu_row(&theme, &prepared, 2, 80);
    assert!(empty.contains("No Codex skills found."));
}

#[test]
fn skills_menu_degrades_to_one_complete_item_in_a_tiny_row_budget() {
    let theme = RenderTheme::default();
    let skills = [skill("managed", "managed description", SkillSource::GlobalTrogonai)];
    let projection = SkillsMenuProjection {
        active: true,
        items: &skills,
        ..SkillsMenuProjection::default()
    };
    let prepared = prepare_skills_menu(projection, 3).expect("prepared menu");
    assert_eq!(prepared.row_count(), 3);

    let title = compose_skills_menu_row(&theme, &prepared, 2, 12);
    assert!(title.contains("managed"));
    assert!(visible_width_ignoring_ansi(&title) <= 12);
}

#[test]
fn prepared_skills_menu_keeps_a_mixed_source_scrolled_window_aligned() {
    let theme = RenderTheme::default();
    let skills = [
        skill("a", "compat", SkillSource::GlobalClaw),
        skill("workspace", "workspace", SkillSource::WorkspaceShared),
        skill("managed", "managed", SkillSource::GlobalTrogonai),
        skill("much-longer", "compat", SkillSource::GlobalOpencode),
    ];
    let projection = SkillsMenuProjection {
        active: true,
        items: &skills,
        selected_index: 3,
        ..SkillsMenuProjection::default()
    };

    let prepared = prepare_skills_menu(projection, 4).expect("prepared menu");
    assert_eq!(prepared.window_start, 2);
    assert_eq!(prepared.visible_skills.len(), 2);
    assert_eq!(prepared.visible_skills[0].name().as_str(), "a");
    assert_eq!(prepared.visible_skills[1].name().as_str(), "much-longer");

    let first = compose_skills_menu_row(&theme, &prepared, 2, 80);
    let second = compose_skills_menu_row(&theme, &prepared, 3, 80);

    let first_scope = first.find("Claw · Global").expect("first scope label");
    let second_scope = second.find("OpenCode · Global").expect("second scope label");
    assert_eq!(
        visible_width_ignoring_ansi(&first[..first_scope]),
        visible_width_ignoring_ansi(&second[..second_scope])
    );
    assert!(second.contains(theme.selected_completion_style.as_ref()));
}

#[test]
fn skills_menu_result_rows_preserve_content_within_one_through_four_columns() {
    let theme = RenderTheme::default();
    let skill = skill("managed", "managed description", SkillSource::GlobalTrogonai);

    for width in 1_u16..=4 {
        let row = compose_skill_title_row(&theme, &skill, true, None, 0, width);
        assert!(visible_width_ignoring_ansi(&row) <= usize::from(width));
        assert!(!row.contains('●'));
    }
}

#[test]
fn inline_skills_menu_shows_six_roomy_items_and_prioritizes_selection_when_tiny() {
    let theme = RenderTheme::default();
    let skills = [
        skill("one", "", SkillSource::GlobalTrogonai),
        skill("two", "", SkillSource::GlobalTrogonai),
        skill("three", "", SkillSource::GlobalTrogonai),
        skill("four", "", SkillSource::GlobalTrogonai),
        skill("five", "", SkillSource::GlobalTrogonai),
        skill("six", "", SkillSource::GlobalTrogonai),
        skill("seven", "", SkillSource::GlobalTrogonai),
    ];
    let projection = SkillsMenuProjection {
        active: true,
        items: &skills,
        selected_index: 6,
        ..SkillsMenuProjection::default()
    };

    let roomy = prepare_inline_skills_menu(projection, 8).expect("prepared inline menu");
    assert_eq!(roomy.row_count(), 8);
    assert_eq!(inline_visible_navigation_rows_for_budget(projection, 8), 6);
    assert_eq!(roomy.window_start, 1);

    let tiny = prepare_inline_skills_menu(projection, 1).expect("prepared tiny inline menu");
    assert_eq!(tiny.row_count(), 1);
    assert_eq!(inline_visible_navigation_rows_for_budget(projection, 1), 1);
    let tiny_row = compose_skills_menu_row(&theme, &tiny, 0, 20);
    assert!(tiny_row.contains("seven"));
    assert!(!tiny_row.contains("Skills"));
}

#[test]
fn inline_skills_menu_keeps_an_empty_result_visible_at_one_row() {
    let theme = RenderTheme::default();
    let skills = [skill("managed", "", SkillSource::GlobalTrogonai)];
    let projection = SkillsMenuProjection {
        active: true,
        items: &skills,
        query: "missing",
        ..SkillsMenuProjection::default()
    };

    let prepared = prepare_inline_skills_menu(projection, 1).expect("prepared inline menu");
    let row = compose_skills_menu_row(&theme, &prepared, 0, 24);
    assert!(row.contains("No skills found."));
}

#[test]
fn inline_skills_menu_aligns_sources_beside_the_widest_matching_name() {
    let theme = RenderTheme::default();
    let skills = [
        skill("a", "compat", SkillSource::GlobalClaw),
        skill("workspace", "workspace", SkillSource::WorkspaceShared),
        skill("managed", "managed", SkillSource::GlobalTrogonai),
        skill("much-longer", "compat", SkillSource::GlobalOpencode),
    ];
    let projection = SkillsMenuProjection {
        active: true,
        items: &skills,
        selected_index: 3,
        ..SkillsMenuProjection::default()
    };

    let prepared = prepare_inline_skills_menu(projection, 4).expect("prepared inline menu");
    assert_eq!(prepared.window_start, 2);
    assert_eq!(prepared.visible_skills.len(), 2);
    assert_eq!(prepared.skill_at_visible_offset(0).unwrap().name().as_str(), "a");
    assert_eq!(
        prepared.skill_at_visible_offset(1).unwrap().name().as_str(),
        "much-longer"
    );

    let first = compose_skills_menu_row(&theme, &prepared, 2, 80);
    let second = compose_skills_menu_row(&theme, &prepared, 3, 80);

    let first_scope = first.find("Claw · Global").expect("first scope label");
    let second_scope = second.find("OpenCode · Global").expect("second scope label");
    assert_eq!(
        visible_width_ignoring_ansi(&first[..first_scope]),
        visible_width_ignoring_ansi(&second[..second_scope])
    );
    assert_eq!(visible_width_ignoring_ansi(&first[..first_scope]), 17);
    assert!(second.contains(theme.selected_completion_style.as_ref()));
}

#[test]
fn inline_source_column_stays_fixed_to_the_widest_matching_skill_across_scroll_windows() {
    let theme = RenderTheme::default();
    let skills = [
        skill("one", "", SkillSource::GlobalOpencode),
        skill("longest-skill-name", "", SkillSource::GlobalOpencode),
        skill("three", "", SkillSource::GlobalOpencode),
        skill("four", "", SkillSource::GlobalOpencode),
    ];

    let first_window = prepare_inline_skills_menu(
        SkillsMenuProjection {
            active: true,
            items: &skills,
            ..SkillsMenuProjection::default()
        },
        4,
    )
    .expect("first inline window");
    let first_row = compose_skills_menu_row(&theme, &first_window, 2, 80);

    let second_window = prepare_inline_skills_menu(
        SkillsMenuProjection {
            active: true,
            items: &skills,
            selected_index: 3,
            ..SkillsMenuProjection::default()
        },
        4,
    )
    .expect("second inline window");
    let second_row = compose_skills_menu_row(&theme, &second_window, 2, 80);

    let first_scope = first_row.find("OpenCode · Global").expect("first scope label");
    let second_scope = second_row.find("OpenCode · Global").expect("second scope label");
    assert_eq!(visible_width_ignoring_ansi(&first_row[..first_scope]), 24);
    assert_eq!(
        visible_width_ignoring_ansi(&first_row[..first_scope]),
        visible_width_ignoring_ansi(&second_row[..second_scope])
    );
}
