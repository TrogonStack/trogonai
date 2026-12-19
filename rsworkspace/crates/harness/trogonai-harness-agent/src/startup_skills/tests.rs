use futures_executor::block_on;
use trogonai_harness_host::MapEnvironment;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_skills::RootPolicy;

use super::*;

fn policy() -> RootPolicy<'static> {
    trogonai_harness_skills::roots::ROOT_POLICY
}

#[test]
fn returns_empty_defaults_when_home_is_missing() {
    let environment = MapEnvironment::new();
    let files = MemoryFileSystem::new();

    let loaded = block_on(load_skills(
        &environment,
        SkillHost::new(&files, Some(&files)),
        Path::new("/tmp/workspace"),
        &policy(),
        &SymlinkAuthorities::default(),
    ));

    assert_eq!(loaded, LoadedSkills::default());
    assert_eq!(block_on(resolve_skills_home(&environment, &files)), None);
}

#[test]
fn a_relative_home_reads_as_missing() {
    let environment = MapEnvironment::new().with("HOME", "relative/home");
    let files = MemoryFileSystem::new().with_file(
        "relative/home/.trogonai-agent/skills/review/SKILL.md",
        "---\nname: review\ndescription: Review code\n---\nbody",
    );

    let loaded = block_on(load_skills(
        &environment,
        SkillHost::new(&files, Some(&files)),
        Path::new("/tmp/workspace"),
        &policy(),
        &SymlinkAuthorities::default(),
    ));

    assert_eq!(loaded, LoadedSkills::default());
    assert_eq!(block_on(resolve_skills_home(&environment, &files)), None);
}

#[test]
fn loads_managed_skills_under_home() {
    let files = MemoryFileSystem::new().with_file(
        "/home/ada/.trogonai-agent/skills/demo/SKILL.md",
        "---\nname: demo\ndescription: Demo skill\n---\nUse this for tests.",
    );
    let environment = MapEnvironment::new().with("HOME", "/home/ada");

    let loaded = block_on(load_skills(
        &environment,
        SkillHost::new(&files, Some(&files)),
        Path::new("/home/ada/workspace"),
        &policy(),
        &SymlinkAuthorities::default(),
    ));

    assert_eq!(loaded.dir, Path::new("/home/ada/.trogonai-agent/skills"));
    assert_eq!(loaded.skills.len(), 1);
    assert_eq!(loaded.skills[0].name().as_str(), "demo");
    assert!(loaded.diagnostics.is_empty());
    assert_eq!(
        block_on(resolve_skills_home(&environment, &files)),
        Some(PathBuf::from("/home/ada"))
    );
}

#[test]
fn canonicalizes_a_symlinked_home_before_discovering_optional_roots() {
    let files = MemoryFileSystem::new()
        .with_directory("/real-home/workspace")
        .with_link("/linked-home", "/real-home");
    let environment = MapEnvironment::new().with("HOME", "/linked-home");

    let loaded = block_on(load_skills(
        &environment,
        SkillHost::new(&files, Some(&files)),
        Path::new("/real-home/workspace"),
        &policy(),
        &SymlinkAuthorities::default(),
    ));

    assert_eq!(
        block_on(resolve_skills_home(&environment, &files)),
        Some(PathBuf::from("/real-home"))
    );
    assert_eq!(loaded.dir, Path::new("/real-home/.trogonai-agent/skills"));
}
