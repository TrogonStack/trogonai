use super::*;
use crate::contract::SkillSource;
use crate::skill::SkillName;
use std::path::PathBuf;

fn skill(name: &str, description: &str, source: SkillSource) -> Skill {
    Skill::new(
        SkillName::new(name).expect("test name is usable"),
        description.to_owned(),
        PathBuf::new(),
        source,
    )
}

#[test]
fn an_empty_catalog_says_so() {
    assert_eq!(list_skills_summary(&[]), "No skills available.\n");
}

#[test]
fn the_listing_groups_by_source_and_omits_an_empty_description() {
    let skills = [
        skill("managed", "installed", SkillSource::GlobalTrogonai),
        skill("local", "", SkillSource::WorkspaceShared),
        skill("compat", "external", SkillSource::GlobalAgents),
    ];

    assert_eq!(
        list_skills_summary(&skills),
        concat!(
            "Visible skills (3):\n",
            "\n",
            "Managed installs (1):\n",
            "  - managed: installed [global ~/.trogonai-agent/skills]\n",
            "\n",
            "Workspace skills (1):\n",
            "  - local [workspace skills/]\n",
            "\n",
            "Compatibility roots (1):\n",
            "  - compat: external [global ~/.agents/skills]\n",
        )
    );
}

#[test]
fn only_the_source_label_is_styled() {
    let skills = [skill("managed", "installed", SkillSource::GlobalTrogonai)];
    let rendered = list_skills_summary_styled(
        &skills,
        SkillSummaryStyles {
            source_label_style: "\x1b[38;5;245m",
            reset_style: "\x1b[0m",
        },
    );

    assert!(rendered.contains("  - managed: installed \x1b[38;5;245m[global ~/.trogonai-agent/skills]\x1b[0m\n"));
    assert!(!rendered.contains("\x1b[38;5;245mmanaged"));
    assert!(!rendered.contains("\x1b[38;5;245minstalled"));
}
