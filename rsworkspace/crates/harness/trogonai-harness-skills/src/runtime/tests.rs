use super::*;

use crate::contract::SkillSource;
use crate::diagnostic::SkillDiagnosticCause;
use crate::skill::SkillName;

fn skill(name: &str, description: &str, source: SkillSource) -> Skill {
    Skill::new(
        SkillName::new(name).expect("test name is usable"),
        description.to_owned(),
        PathBuf::new(),
        source,
    )
}

fn catalog() -> Vec<Skill> {
    vec![
        skill("managed", "managed skill", SkillSource::GlobalTrogonai),
        skill("workspace", "workspace skill", SkillSource::WorkspaceShared),
        skill("compat", "compatibility skill", SkillSource::GlobalAgents),
    ]
}

fn loaded() -> SkillRuntime {
    let mut runtime = SkillRuntime::new();
    runtime.replace_loaded(Some(PathBuf::from("/work")), catalog(), Vec::new());
    runtime
}

fn lost(scope: SkillDiagnosticScope) -> SkillDiagnostic {
    SkillDiagnostic::new(
        "/work/.trogonai-agent/skills/broken",
        SkillSource::WorkspaceShared,
        scope,
        SkillDiagnosticCause::Unreadable,
    )
}

fn selected(runtime: &SkillRuntime) -> Option<&str> {
    runtime.selected_menu_skill().map(|skill| skill.name().as_str())
}

#[test]
fn a_session_that_has_discovered_nothing_knows_nothing() {
    let runtime = SkillRuntime::new();

    assert!(runtime.skills().is_empty());
    assert!(runtime.diagnostics().is_empty());
    assert_eq!(runtime.directory(), None);
    assert!(!runtime.menu().is_active());
}

#[test]
fn a_discovery_is_taken_whole() {
    let mut runtime = SkillRuntime::new();

    runtime.replace_loaded(
        Some(PathBuf::from("/work")),
        catalog(),
        vec![lost(SkillDiagnosticScope::Candidate)],
    );

    assert_eq!(runtime.directory(), Some(Path::new("/work")));
    assert_eq!(runtime.skills().len(), 3);
    assert_eq!(runtime.diagnostics().len(), 1);
}

#[test]
fn a_reload_leaves_the_picker_open_on_a_row_that_still_exists() {
    let mut runtime = loaded();
    runtime.open_menu();
    assert!(runtime.move_menu_selection(1));
    assert!(runtime.move_menu_selection(1));

    runtime.replace_loaded(
        Some(PathBuf::from("/work")),
        vec![skill("managed", "managed skill", SkillSource::GlobalTrogonai)],
        Vec::new(),
    );

    assert!(runtime.menu().is_active());
    assert_eq!(selected(&runtime), Some("managed"));
}

#[test]
fn the_picker_opens_on_the_whole_catalog() {
    let mut runtime = loaded();

    runtime.open_menu();

    assert!(runtime.menu().is_active());
    assert_eq!(runtime.menu().origin(), MenuOrigin::Command);
    assert_eq!(selected(&runtime), Some("managed"));
}

#[test]
fn the_picker_opens_narrowed_by_what_was_typed() {
    let mut runtime = loaded();

    runtime.open_menu_with_query(MenuOrigin::Slash, None, "compat");

    assert_eq!(runtime.menu().query(), "compat");
    assert_eq!(selected(&runtime), Some("compat"));
}

#[test]
fn the_picker_opens_on_a_named_skill() {
    let mut runtime = loaded();

    assert!(runtime.open_menu_focused_by_name("workspace"));
    assert_eq!(selected(&runtime), Some("workspace"));
}

#[test]
fn a_name_the_catalog_does_not_answer_to_opens_nothing() {
    let mut runtime = loaded();

    assert!(!runtime.open_menu_focused_by_name("absent"));
    assert!(!runtime.menu().is_active());
}

#[test]
fn a_mention_picker_hides_when_the_query_matches_nothing() {
    let mut runtime = loaded();

    assert!(!runtime.menu_visible());

    runtime.open_menu_with_query(MenuOrigin::Command, None, "missing");
    assert!(runtime.menu_visible());

    runtime.open_menu_with_query(MenuOrigin::Dollar, None, "");
    assert!(runtime.menu_visible());

    runtime.set_menu_query("missing");
    assert!(!runtime.menu_visible());

    runtime.set_menu_query("managed");
    assert!(runtime.menu_visible());

    runtime.close_menu();
    assert!(!runtime.menu_visible());
}

#[test]
fn a_closed_picker_has_nothing_selected() {
    let mut runtime = loaded();
    runtime.open_menu();

    runtime.close_menu();

    assert!(!runtime.menu().is_active());
    assert!(runtime.selected_menu_skill().is_none());
}

#[test]
fn the_selection_moves_by_rows_and_by_pages_and_across_roots() {
    let mut runtime = loaded();
    runtime.open_menu();

    assert!(runtime.move_menu_selection(1));
    assert!(runtime.move_menu_selection_visible_rows(-1, 2));
    assert!(runtime.move_menu_source_filter(MenuStep::Next));
}

#[test]
fn a_complete_discovery_says_nothing_about_what_is_missing() {
    let runtime = loaded();

    let section = runtime.bounded_prompt_section(&Limits::default(), None);

    assert!(!section.text.contains("skill_discovery_warning"));
    assert_eq!(section.diagnostic_notice, None);
}

#[test]
fn a_skipped_candidate_is_counted_where_the_model_can_read_it() {
    let mut runtime = loaded();
    runtime.replace_loaded(
        Some(PathBuf::from("/work")),
        catalog(),
        vec![lost(SkillDiagnosticScope::Candidate)],
    );

    let section = runtime.bounded_prompt_section(&Limits::default(), None);

    assert!(section.text.starts_with(
        "<skill_discovery_warning skipped_candidate_count=\"1\" incomplete_root_count=\"0\" \
             missing_from_incomplete_roots=\"0\" />\n"
    ));
    assert!(section.text.contains("available_skills"));
}

#[test]
fn a_root_nobody_could_read_says_how_much_is_unknown() {
    let mut runtime = loaded();
    runtime.replace_loaded(
        Some(PathBuf::from("/work")),
        catalog(),
        vec![lost(SkillDiagnosticScope::Root), lost(SkillDiagnosticScope::Candidate)],
    );

    let section = runtime.bounded_prompt_section(&Limits::default(), None);

    assert!(section.text.starts_with(
        "<skill_discovery_warning skipped_candidate_count=\"1\" incomplete_root_count=\"1\" \
             missing_from_incomplete_roots=\"unknown\" />\n"
    ));
}

#[test]
fn what_could_not_be_read_is_also_addressed_to_the_person() {
    let mut runtime = loaded();
    runtime.replace_loaded(
        Some(PathBuf::from("/work")),
        catalog(),
        vec![lost(SkillDiagnosticScope::Candidate)],
    );

    let section = runtime.bounded_prompt_section(&Limits::default(), Some(Path::new("/tmp/trogonai.log")));

    let notice = section
        .diagnostic_notice
        .expect("a lost candidate is worth telling the person about");
    assert!(notice.starts_with("skill discovery warning: candidate \""));
    assert!(notice.ends_with("; see \"/tmp/trogonai.log\" for details"));
}
