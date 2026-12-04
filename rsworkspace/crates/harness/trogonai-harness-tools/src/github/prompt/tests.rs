use super::*;

fn in_repository() -> GitSnapshot {
    GitSnapshot::new(true, "Git snapshot\nBranch: feature\n")
}

#[test]
fn a_pull_request_prompt_uses_readable_title_and_body_rules() {
    let prompt =
        build_prompt(Workflow::PullRequest, " ready for review \n", &in_repository()).expect("in a repository");
    assert!(prompt.starts_with("Draft a GitHub pull request"));
    assert!(prompt.contains("Additional context: ready for review."));
    assert!(prompt.contains("Return only a plain-text title, a blank line"));
    assert!(prompt.contains("GitHub-flavored Markdown body"));
    assert!(prompt.contains("user or project instructions for the body; they take precedence"));
    assert!(prompt.contains("'## Summary' and '## Testing'"));
    assert!(prompt.contains("lists, inline code, or fenced code blocks only where useful"));
    assert!(prompt.ends_with("unless I explicitly ask you to."));
}

#[test]
fn an_issue_prompt_without_context_preserves_plain_title_and_override_rules() {
    let snapshot = GitSnapshot::new(false, "Git snapshot\nBranch: unavailable\n");
    let prompt = build_prompt(Workflow::Issue, " \t\r\n", &snapshot).expect("issue draft");
    assert!(prompt.starts_with("Draft a GitHub issue"));
    assert!(!prompt.contains("Additional context:"));
    assert!(prompt.contains("Return only a plain-text title, a blank line"));
    assert!(prompt.contains("user or project instructions for the body; they take precedence"));
    assert!(prompt.contains("'## Steps to Reproduce'"));
    assert!(prompt.ends_with("unless I explicitly ask you to."));
}

#[test]
fn an_issue_can_be_drafted_outside_a_repository_and_a_pull_request_cannot() {
    let outside = GitSnapshot::new(false, "Git snapshot\nBranch: unavailable\n");
    assert_eq!(
        build_prompt(Workflow::PullRequest, "", &outside),
        Err(NotGitRepositoryError),
    );
    assert!(build_prompt(Workflow::Issue, "", &outside).is_ok());
}

#[test]
fn each_workflow_asks_only_for_its_own_sections() {
    let pull_request = build_prompt(Workflow::PullRequest, "", &in_repository()).expect("in a repository");
    assert!(pull_request.contains("## Testing"));
    assert!(!pull_request.contains("## Steps to Reproduce"));

    let issue = build_prompt(Workflow::Issue, "", &in_repository()).expect("issues need no repository");
    assert!(issue.contains("## Steps to Reproduce"));
    assert!(!issue.contains("## Testing"));
}

#[test]
fn a_context_that_is_only_whitespace_reads_as_no_context_at_all() {
    assert_eq!(
        build_prompt(Workflow::Issue, "   \t ", &in_repository()),
        build_prompt(Workflow::Issue, "", &in_repository()),
    );
    assert!(
        !build_prompt(Workflow::Issue, " \n", &in_repository())
            .expect("issues need no repository")
            .contains("Additional context:"),
    );
}
