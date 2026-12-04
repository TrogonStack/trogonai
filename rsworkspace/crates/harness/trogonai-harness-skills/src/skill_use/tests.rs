//! Unit tests.

use super::*;

#[test]
fn a_load_is_named_for_the_skill_alone() {
    assert_eq!(skill_use("deploy", None), Some(SkillUse::loaded("deploy")));
    assert_eq!(
        skill_use("deploy", Some("SKILL.md")),
        Some(SkillUse::loaded("deploy")),
        "a read of the skill's own file is a load of it"
    );
    assert_eq!(
        skill_use("deploy", Some("")),
        Some(SkillUse::loaded("deploy")),
        "an empty resource reads the skill's own file"
    );
}

#[test]
fn a_resource_is_named_by_its_path_inside_the_skill() {
    assert_eq!(
        skill_use("deploy", Some("docs/runbook.md")),
        Some(SkillUse::reading("deploy", "docs/runbook.md"))
    );
    assert_eq!(
        skill_use("deploy", Some("docs\\runbook.md")),
        Some(SkillUse::reading("deploy", "docs/runbook.md")),
        "one separator throughout, whichever the skill was written with"
    );
}

#[test]
fn a_name_or_resource_no_skill_could_have_names_nothing() {
    assert_eq!(skill_use("/home/dev/.trogonai-agent/skills/deploy", None), None);
    assert_eq!(skill_use("deploy", Some("/home/dev/.ssh/id_ed25519")), None);
    assert_eq!(skill_use("deploy", Some("../other/SKILL.md")), None);
    assert_eq!(skill_use("deploy", Some("/")), None);
}
