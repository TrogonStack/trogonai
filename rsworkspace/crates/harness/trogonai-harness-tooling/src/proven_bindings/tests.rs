use super::*;

#[test]
fn direct_git_push_branch_proof_accepts_only_explicit_literal_operands() {
    assert_eq!(
        direct_git_push_branch("git push origin feature/media-ui"),
        Some("feature/media-ui".to_owned())
    );
    assert_eq!(
        direct_git_push_branch("git push origin 'feature/media-ui'"),
        Some("feature/media-ui".to_owned())
    );
    for command in [
        "rtk git push origin feature/media-ui",
        "git push origin HEAD",
        "git push origin $BRANCH",
        "git push origin \"${BRANCH}\"",
        "git push origin `current-branch`",
        "git push origin $(current-branch)",
        "git push origin feature/*",
        "git push origin feature/media-ui && printf done",
    ] {
        assert!(direct_git_push_branch(command).is_none(), "{command}");
    }
}
