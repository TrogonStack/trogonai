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

#[test]
fn a_resource_rooted_on_any_system_names_nothing() {
    // Each of these would read a file inside the skill, but sent as a name
    // they would say where someone keeps their files.
    for resource in [
        "C:\\Users\\dev\\notes.md",
        "c:/Users/dev/notes.md",
        "\\Windows\\System32\\drivers\\etc\\hosts",
        "\\\\server\\share\\notes.md",
        " /home/dev/notes.md",
    ] {
        assert_eq!(skill_use("deploy", Some(resource)), None, "{resource}");
    }
    for resource in ["docs/time-10:30.md", "time-10:30.md", "10:30.md"] {
        assert_eq!(
            skill_use("deploy", Some(resource)),
            Some(SkillUse::reading("deploy", resource)),
            "only a letter and a colon at the start is a drive: {resource}"
        );
    }
}
