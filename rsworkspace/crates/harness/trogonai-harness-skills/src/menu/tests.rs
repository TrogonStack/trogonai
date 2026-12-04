use super::*;
use crate::skill::{SkillName, display_source};
use std::path::PathBuf;

fn skill(name: &str, description: &str, source: SkillSource) -> Skill {
    Skill::new(
        SkillName::new(name).expect("test name is usable"),
        description.to_owned(),
        PathBuf::new(),
        source,
    )
}

fn names<'s>(view: MenuView<'s, '_>) -> Vec<&'s str> {
    view.skills_from(0).map(|skill| skill.name().as_str()).collect()
}

#[test]
fn menu_origins_classify_mention_surfaces_exhaustively() {
    assert!(MenuOrigin::Dollar.is_mention());
    assert!(MenuOrigin::Paste.is_mention());
    assert!(!MenuOrigin::Command.is_mention());
    assert!(!MenuOrigin::Slash.is_mention());
}

#[test]
fn name_completion_returns_the_first_canonical_prefix_suffix() {
    let skills = [
        skill("managed-menu", "", SkillSource::GlobalTrogonai),
        skill("manual-review", "", SkillSource::WorkspaceShared),
    ];

    let completion = first_name_completion(&skills, "MAN").expect("a name continues the query");
    assert_eq!(completion.skill.name().as_str(), "managed-menu");
    assert_eq!(completion.suffix, "aged-menu");
}

#[test]
fn name_completion_ignores_empty_exact_and_metadata_only_matches() {
    let skills = [Skill::new(
        SkillName::new("review").expect("test name is usable"),
        "managed workflow".to_owned(),
        PathBuf::from("/tmp/managed-menu"),
        SkillSource::GlobalTrogonai,
    )];

    assert_eq!(first_name_completion(&skills, ""), None);
    assert_eq!(first_name_completion(&skills, "review"), None);
    assert_eq!(first_name_completion(&skills, "managed"), None);
}

#[test]
fn group_labels_distinguish_managed_workspace_and_compatibility_roots() {
    assert_eq!(SkillSource::GlobalTrogonai.group().label(), "Managed installs");
    assert_eq!(SkillSource::WorkspaceShared.group().label(), "Workspace skills");
    assert_eq!(SkillSource::WorkspaceAgents.group().label(), "Compatibility roots");
    assert_eq!(SkillSource::GlobalClaude.group().label(), "Compatibility roots");
    assert_eq!(SkillSource::GlobalCodex.group().label(), "Compatibility roots");
}

#[test]
fn display_source_is_present_only_for_ambiguous_names() {
    let skills = [
        skill("review", "managed skill", SkillSource::GlobalTrogonai),
        skill("review", "workspace skill", SkillSource::WorkspaceShared),
        skill("deploy", "workspace skill", SkillSource::WorkspaceShared),
    ];

    assert_eq!(display_source(&skills, &skills[0]), Some(SkillSource::GlobalTrogonai));
    assert_eq!(display_source(&skills, &skills[1]), Some(SkillSource::WorkspaceShared));
    assert_eq!(display_source(&skills, &skills[2]), None);
}

#[test]
fn display_order_groups_by_source_without_copying_inventory() {
    let skills = [
        skill("compat", "compatibility skill", SkillSource::GlobalAgents),
        skill("workspace", "workspace skill", SkillSource::WorkspaceShared),
        skill("managed", "managed skill", SkillSource::GlobalTrogonai),
    ];

    let all = MenuView::new(&skills, SourceFilter::All, "");
    assert_eq!(names(all), ["managed", "workspace", "compat"]);

    let agents = MenuView::new(&skills, SourceFilter::Agents, "");
    assert_eq!(agents.skill_at(0).map(|skill| skill.name().as_str()), Some("compat"));
    assert_eq!(MenuView::new(&skills, SourceFilter::Codex, "").skill_at(0), None);
}

#[test]
fn query_view_preserves_grouped_display_and_actual_indexes() {
    let skills = [
        skill("review", "compatibility skill", SkillSource::GlobalAgents),
        skill("review", "workspace skill", SkillSource::WorkspaceShared),
        skill("review", "managed skill", SkillSource::GlobalTrogonai),
        skill("deploy", "managed skill", SkillSource::GlobalTrogonai),
    ];
    let view = MenuView::new(&skills, SourceFilter::All, "review");

    assert_eq!(view.count(), 3);
    assert_eq!(view.actual_index_at(0), Some(2));
    assert_eq!(view.actual_index_at(1), Some(1));
    assert_eq!(view.actual_index_at(2), Some(0));
    assert_eq!(view.display_index_of(1), Some(1));
    assert_eq!(view.display_index_of(3), None);
    assert_eq!(view.skill_at(0).map(Skill::description), Some("managed skill"));
}

#[test]
fn query_ranks_name_matches_before_metadata_matches() {
    let skills = [
        skill("metadata-first", "zig workflow", SkillSource::GlobalTrogonai),
        skill("contains-zig-name", "compatibility skill", SkillSource::GlobalAgents),
        skill("zig-best-practices", "compatibility skill", SkillSource::GlobalAgents),
        skill("workspace-zig-name", "workspace skill", SkillSource::WorkspaceShared),
    ];
    let view = MenuView::new(&skills, SourceFilter::All, "zig");

    assert_eq!(view.count(), 4);
    assert_eq!(
        names(view),
        [
            "zig-best-practices",
            "workspace-zig-name",
            "contains-zig-name",
            "metadata-first",
        ]
    );
    assert_eq!(view.actual_index_at(0), Some(2));
    assert_eq!(view.display_index_of(0), Some(3));
}

#[test]
fn a_bounded_query_range_reads_in_display_order() {
    let skills = [
        skill("metadata-first", "zig workflow", SkillSource::GlobalTrogonai),
        skill("contains-zig-name", "compatibility skill", SkillSource::GlobalAgents),
        skill("zig-best-practices", "compatibility skill", SkillSource::GlobalAgents),
        skill("workspace-zig-name", "workspace skill", SkillSource::WorkspaceShared),
    ];

    let range: Vec<&str> = MenuView::new(&skills, SourceFilter::All, "zig")
        .skills_from(1)
        .take(3)
        .map(|skill| skill.name().as_str())
        .collect();
    assert_eq!(range, ["workspace-zig-name", "contains-zig-name", "metadata-first"]);

    let filtered: Vec<&str> = MenuView::new(&skills, SourceFilter::Agents, "zig")
        .skills_from(0)
        .take(1)
        .map(|skill| skill.name().as_str())
        .collect();
    assert_eq!(filtered, ["zig-best-practices"]);

    assert_eq!(
        MenuView::new(&skills, SourceFilter::All, "zig")
            .skills_from(skills.len())
            .count(),
        0
    );
    assert_eq!(
        MenuView::new(&skills, SourceFilter::All, "zig")
            .skills_from(0)
            .take(0)
            .count(),
        0
    );
}

#[test]
fn an_empty_query_and_source_filters_preserve_source_grouping() {
    let skills = [
        skill("compat", "zig compatibility", SkillSource::GlobalAgents),
        skill("workspace", "zig workspace", SkillSource::WorkspaceShared),
        skill("managed", "zig managed", SkillSource::GlobalTrogonai),
    ];

    assert_eq!(
        names(MenuView::new(&skills, SourceFilter::All, "")),
        ["managed", "workspace", "compat"]
    );
    assert_eq!(
        MenuView::new(&skills, SourceFilter::Agents, "zig")
            .skill_at(0)
            .map(|skill| skill.name().as_str()),
        Some("compat")
    );
    assert_eq!(MenuView::new(&skills, SourceFilter::Agents, "zig").count(), 1);
}

#[test]
fn the_menu_opens_focuses_moves_and_clamps_loaded_items() {
    let skills = [
        skill("managed", "managed skill", SkillSource::GlobalTrogonai),
        skill("workspace", "workspace skill", SkillSource::WorkspaceShared),
        skill("compat", "compatibility skill", SkillSource::GlobalAgents),
    ];
    let mut menu = SkillMenu::new();

    menu.open(&skills);
    assert!(menu.is_active());
    assert_eq!(menu.selected_index(), 0);
    assert_eq!(
        menu.selected_skill(&skills).map(|skill| skill.name().as_str()),
        Some("managed")
    );

    assert!(menu.move_selection(&skills, -1));
    assert_eq!(menu.selected_index(), 0);
    assert_eq!(
        menu.selected_skill(&skills).map(|skill| skill.name().as_str()),
        Some("managed")
    );

    assert!(menu.move_selection(&skills, 1));
    assert!(menu.move_selection(&skills, 1));
    assert!(menu.move_selection(&skills, 1));
    assert_eq!(menu.selected_index(), 2);
    assert_eq!(
        menu.selected_skill(&skills).map(|skill| skill.name().as_str()),
        Some("compat")
    );

    assert!(menu.open_focused_by_name(&skills, "workspace"));
    assert_eq!(menu.source_filter(), SourceFilter::Workspace);
    assert_eq!(menu.selected_index(), 0);
    assert_eq!(
        menu.selected_skill(&skills).map(|skill| skill.name().as_str()),
        Some("workspace")
    );

    assert!(menu.move_source_filter(&skills, MenuStep::Next));
    assert_eq!(menu.source_filter(), SourceFilter::Claude);
    assert_eq!(menu.selected_skill(&skills), None);
    assert!(menu.move_source_filter(&skills, MenuStep::Previous));
    assert_eq!(menu.source_filter(), SourceFilter::Workspace);
    assert_eq!(
        menu.selected_skill(&skills).map(|skill| skill.name().as_str()),
        Some("workspace")
    );

    let shrunk = &skills[..1];
    menu.open(&skills);
    assert!(menu.move_selection(&skills, 1));
    assert!(menu.move_selection(&skills, 1));
    assert_eq!(menu.selected_index(), 2);
    menu.clamp(shrunk);
    assert!(menu.is_active());
    assert_eq!(menu.selected_index(), 0);
    assert_eq!(
        menu.selected_skill(shrunk).map(|skill| skill.name().as_str()),
        Some("managed")
    );

    menu.close();
    assert!(!menu.is_active());
    assert_eq!(menu.selected_skill(&skills), None);
}

#[test]
fn movement_uses_rendered_visible_rows_before_scrolling() {
    let skills: Vec<Skill> = (0..10)
        .map(|index| {
            skill(
                &format!("skill-{index:02}"),
                &format!("skill {index:02}"),
                SkillSource::GlobalTrogonai,
            )
        })
        .collect();
    let mut menu = SkillMenu::new();

    menu.open(&skills);
    let visible_rows: u16 = 8;

    for step in 0..usize::from(visible_rows - 1) {
        assert!(menu.move_selection_visible_rows(&skills, 1, visible_rows));
        assert_eq!(menu.selected_index(), step + 1);
        assert_eq!(menu.window().start(), 0);
    }

    assert!(menu.move_selection_visible_rows(&skills, 1, visible_rows));
    assert_eq!(menu.selected_index(), 8);
    assert_eq!(menu.window().start(), 1);

    assert!(menu.move_selection_visible_rows(&skills, -1, visible_rows));
    assert_eq!(menu.selected_index(), 7);
    assert_eq!(menu.window().start(), 1);
}

#[test]
fn focus_refuses_an_ambiguous_duplicate_name() {
    let skills = [
        skill("review", "managed wins", SkillSource::GlobalTrogonai),
        skill("review", "compat duplicate", SkillSource::GlobalAgents),
    ];
    let mut menu = SkillMenu::new();

    assert!(!menu.open_focused_by_name(&skills, "review"));
    assert!(!menu.is_active());
}

#[test]
fn a_long_query_is_cut_on_a_character_boundary() {
    let mut menu = SkillMenu::new();
    let query = format!("a{}", "é".repeat(MAX_QUERY_BYTES));

    menu.set_query(&query);
    assert_eq!(menu.query().len(), MAX_QUERY_BYTES - 1);
    assert_eq!(menu.query().chars().count(), 1 + (MAX_QUERY_BYTES - 2) / 2);
    assert!(query.starts_with(menu.query()));
}
