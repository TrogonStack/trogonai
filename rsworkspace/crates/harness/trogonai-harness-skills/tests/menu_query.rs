//! Public skill picker query and mention ownership regressions.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
use std::path::PathBuf;
use trogonai_harness_skills::{
    SkillSource,
    menu::{MenuOrigin, MenuView, SourceFilter},
    runtime::SkillRuntime,
    skill::{Skill, SkillName},
};

fn skill(name: &str, description: &str) -> Skill {
    Skill::new(
        SkillName::new(name).unwrap(),
        description.into(),
        PathBuf::from("/skills").join(name),
        SkillSource::WorkspaceShared,
    )
}

#[test]
fn finished_mentions_yield_enter_while_literal_dotted_names_remain_owned() {
    let mut runtime = SkillRuntime::new();
    runtime.replace_loaded(
        None,
        vec![
            skill("trogonai-commit", "commit workflow"),
            skill("my.skill", "review workflow"),
        ],
        vec![],
    );
    runtime.open_menu_with_query(MenuOrigin::Dollar, None, "trogonai-commit.");
    assert!(!runtime.menu_visible());
    runtime.set_menu_query("my.sk");
    assert!(runtime.menu_visible());
    runtime.set_menu_query("review.");
    assert!(!runtime.menu_visible());
    runtime.set_menu_query("trogonaic");
    assert!(runtime.menu_visible());
    assert_eq!(
        runtime.selected_menu_skill().unwrap().name().as_str(),
        "trogonai-commit"
    );
}

#[test]
fn names_outrank_prose_and_punctuation_stays_literal() {
    let skills = [
        skill("review", "publish releases"),
        skill("release-notes", "review workflow"),
    ];
    let names: Vec<_> = MenuView::new(&skills, SourceFilter::All, "rls")
        .map(|entry| skills[entry.actual_index].name().as_str())
        .collect();
    assert_eq!(names, ["release-notes"]);
    assert_eq!(MenuView::new(&skills, SourceFilter::All, "/").count(), 2);
    assert_eq!(MenuView::new(&skills, SourceFilter::All, "!!!").count(), 0);
}
