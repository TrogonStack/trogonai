use serde_json::json;

use super::*;

#[test]
fn absolute_directories_are_taken_in_order() {
    let parsed = SkillSymlinkAuthorities::parse(&json!(["/Applications/Tool.app/skills", "/nix/store"]))
        .expect("two absolute directories");

    assert_eq!(
        parsed.directories(),
        [
            PathBuf::from("/Applications/Tool.app/skills"),
            PathBuf::from("/nix/store")
        ]
    );
    assert!(
        SkillSymlinkAuthorities::parse(&json!([]))
            .expect("an empty list")
            .directories()
            .is_empty()
    );
}

#[test]
fn each_way_a_list_can_be_wrong_is_refused_by_name() {
    let cases = [
        (json!("/nix/store"), SkillSymlinkAuthoritiesError::NotAList),
        (json!([7]), SkillSymlinkAuthoritiesError::NotAPath { index: 0 }),
        (
            json!(["/ok", "relative/skills"]),
            SkillSymlinkAuthoritiesError::Relative { index: 1 },
        ),
        (
            json!(["/opt/../etc"]),
            SkillSymlinkAuthoritiesError::ParentTraversal { index: 0 },
        ),
        (
            json!(vec!["/nix/store"; MAX_SKILL_SYMLINK_AUTHORITIES + 1]),
            SkillSymlinkAuthoritiesError::TooMany,
        ),
    ];
    for (value, expected) in cases {
        assert_eq!(SkillSymlinkAuthorities::parse(&value), Err(expected), "{value}");
    }
    assert!(SkillSymlinkAuthorities::parse(&json!(vec!["/nix/store"; MAX_SKILL_SYMLINK_AUTHORITIES])).is_ok());
}
