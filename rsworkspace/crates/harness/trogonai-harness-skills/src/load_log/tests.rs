use std::path::PathBuf;

use trogonai_harness_types::ContentHash;

use super::*;

fn file(path: &str, bytes: &[u8]) -> LoadedSkillFile {
    LoadedSkillFile {
        skill: String::from("deploy"),
        path: PathBuf::from(path),
        content_hash: ContentHash::of(bytes),
    }
}

#[test]
fn a_file_read_twice_unchanged_is_recorded_once_and_a_changed_one_at_each_revision() {
    let log = SkillLoadLog::default();
    let shared = log.clone();
    log.record(&file("/skills/deploy/SKILL.md", b"one"));
    shared.record(&file("/skills/deploy/SKILL.md", b"one"));
    shared.record(&file("/skills/deploy/notes.md", b"one"));
    log.record(&file("/skills/deploy/SKILL.md", b"two"));

    assert_eq!(
        log.loaded(),
        vec![
            file("/skills/deploy/SKILL.md", b"one"),
            file("/skills/deploy/notes.md", b"one"),
            file("/skills/deploy/SKILL.md", b"two"),
        ]
    );
}
