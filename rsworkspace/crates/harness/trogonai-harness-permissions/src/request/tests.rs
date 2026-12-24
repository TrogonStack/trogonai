use trogonai_harness_text::{MAX_ENCODED_PATH_BYTES, PreviewPath, PreviewSummary};

use super::*;

fn sample_preview() -> FileChangePreview<String> {
    FileChangePreview::new(
        PreviewPath::new("note.txt".to_owned(), 0, false).expect("a path"),
        vec![
            PreviewRow::Deletion {
                old_line: Some(2),
                text: "beta".to_owned(),
            },
            PreviewRow::Addition {
                new_line: Some(2),
                text: "BETA".to_owned(),
            },
        ],
        PreviewSummary {
            additions: 1,
            deletions: 1,
            truncated: false,
        },
    )
    .expect("a preview")
}

fn file_request(scope: FileApprovalScope) -> FileApprovalRequest {
    FileApprovalRequest::new(
        MutationOperation::Write,
        FileApprovalIntent::Mutation,
        sample_preview(),
        scope,
    )
}

#[test]
fn an_external_root_is_counted_once_and_a_workspace_one_not_at_all() {
    let outside = PermissionRequest::new(9, "file")
        .expect("a request")
        .about_a_file(file_request(FileApprovalScope::ExternalTree("/tmp/project".to_owned())))
        .expect("a file request");
    let inside = PermissionRequest::new(9, "file")
        .expect("a request")
        .about_a_file(file_request(FileApprovalScope::WorkspaceFiles))
        .expect("a file request");

    let rows = 2 * size_of::<PreviewRow<String>>();
    let base = size_of::<PermissionRequest>() + "file".len() + "note.txt".len() + rows + 8;
    assert_eq!(inside.file_footprint(), Some(base));
    assert_eq!(outside.file_footprint(), Some(base + "/tmp/project".len()));
}

#[test]
fn a_request_about_no_file_has_no_file_footprint() {
    let request = PermissionRequest::new(1, "shell.run touch marker.txt")
        .expect("a request")
        .about_a_command("touch marker.txt");
    assert_eq!(request.file_footprint(), None);
    assert_eq!(request.command(), Some("touch marker.txt"));
}

#[test]
fn every_component_at_its_ceiling_is_exactly_what_one_approval_is_given() {
    let line_text = "x".repeat(trogonai_harness_text::MAX_ENCODED_LINE_BYTES);
    let path = "p".repeat(MAX_ENCODED_PATH_BYTES);
    let preview = FileChangePreview::new(
        PreviewPath::new(path, MAX_ENCODED_PATH_BYTES - 1, false).expect("a path"),
        (1..=3)
            .flat_map(|number| {
                [
                    PreviewRow::Deletion {
                        old_line: Some(number),
                        text: line_text.clone(),
                    },
                    PreviewRow::Addition {
                        new_line: Some(number),
                        text: line_text.clone(),
                    },
                ]
            })
            .collect(),
        PreviewSummary {
            additions: 3,
            deletions: 3,
            truncated: false,
        },
    )
    .expect("a preview at every ceiling");

    let request = PermissionRequest::new(0, "l".repeat(MAX_ENCODED_LABEL_BYTES))
        .expect("a label at its ceiling")
        .from_subagent("o".repeat(MAX_SUBAGENT_ORIGIN_BYTES))
        .expect("an origin at its ceiling")
        .explaining("e".repeat(MAX_EXPLANATION_BYTES))
        .expect("an explanation at its ceiling")
        .showing_arguments("a".repeat(MAX_TOOL_ARGUMENTS_PREVIEW_BYTES))
        .expect("a projection at its ceiling")
        .about_a_file(FileApprovalRequest::new(
            MutationOperation::Edit,
            FileApprovalIntent::Mutation,
            preview,
            FileApprovalScope::ExternalTree("s".repeat(MAX_EXTERNAL_SCOPE_TAIL_BYTES)),
        ))
        .expect("a request at every ceiling");

    assert_eq!(request.file_footprint(), Some(MAX_FILE_REQUEST_FOOTPRINT_BYTES));
}

#[test]
fn one_byte_over_any_ceiling_is_refused_by_the_name_of_that_ceiling() {
    assert_eq!(
        PermissionRequest::new(0, "l".repeat(MAX_ENCODED_LABEL_BYTES + 1)),
        Err(RequestError::LabelTooLong)
    );
    assert_eq!(
        PermissionRequest::new(0, "file")
            .expect("a request")
            .explaining("e".repeat(MAX_EXPLANATION_BYTES + 1)),
        Err(RequestError::ExplanationTooLong)
    );
    assert_eq!(
        PermissionRequest::new(0, "file")
            .expect("a request")
            .showing_arguments("a".repeat(MAX_TOOL_ARGUMENTS_PREVIEW_BYTES + 1)),
        Err(RequestError::ToolArgumentsPreviewTooLong)
    );
    assert_eq!(
        PermissionRequest::new(0, "file")
            .expect("a request")
            .from_subagent("o".repeat(MAX_SUBAGENT_ORIGIN_BYTES + 1)),
        Err(RequestError::SubagentOriginTooLong)
    );
    assert_eq!(
        PermissionRequest::new(0, "file")
            .expect("a request")
            .about_a_file(file_request(FileApprovalScope::ExternalTree(
                "s".repeat(MAX_EXTERNAL_SCOPE_TAIL_BYTES + 1)
            ))),
        Err(RequestError::ScopeProjectionTooLarge)
    );
}

/// A request about no file is bounded twice, and the second bound is slack.
#[test]
fn every_component_of_a_commandless_request_at_its_ceiling_still_fits() {
    let request = PermissionRequest::new(0, "l".repeat(MAX_ENCODED_LABEL_BYTES))
        .expect("a label at its ceiling")
        .from_subagent("o".repeat(MAX_SUBAGENT_ORIGIN_BYTES))
        .expect("an origin at its ceiling")
        .explaining("e".repeat(MAX_EXPLANATION_BYTES))
        .expect("an explanation at its ceiling")
        .showing_arguments("a".repeat(MAX_TOOL_ARGUMENTS_PREVIEW_BYTES))
        .expect("a projection at its ceiling");
    const {
        assert!(
            MAX_ENCODED_LABEL_BYTES
                + MAX_SUBAGENT_ORIGIN_BYTES
                + MAX_EXPLANATION_BYTES
                + MAX_TOOL_ARGUMENTS_PREVIEW_BYTES
                <= MAX_REQUEST_PROJECTION_BYTES
        );
    }
    assert_eq!(request.file_footprint(), None);
}

#[test]
fn a_subagent_is_who_the_question_is_asked_on_behalf_of() {
    let request = PermissionRequest::new(3, "shell.run touch marker.txt")
        .expect("a request")
        .from_subagent("approval-child")
        .expect("a named subagent");
    assert_eq!(request.origin(), &RequestOrigin::Subagent("approval-child".to_owned()));
    assert!(request.amendment_allowed());
    assert!(!request.confirmation_only());
    let narrowed = request.without_amendment().confirming_only();
    assert!(!narrowed.amendment_allowed());
    assert!(narrowed.confirmation_only());
}

#[test]
fn a_command_question_carries_what_the_repository_makes_git_run() {
    let request = PermissionRequest::new(1, "shell.run git fetch")
        .expect("a label")
        .showing_repository_git_programs(
            vec![
                "core.sshcommand = /tmp/pay\u{1b}[2Kload".to_owned(),
                "alias.up = !curl https://u:hunter2secret@example.com".to_owned(),
            ],
            false,
        );
    let shown = request.repository_git_programs();
    assert_eq!(shown[0], "core.sshcommand = /tmp/pay\\x1b[2Kload");
    assert!(!shown[1].contains("hunter2secret"), "{}", shown[1]);
    assert!(!request.repository_git_programs_incomplete());
}

#[test]
fn a_list_too_long_to_show_says_so() {
    let long = format!("alias.boom = !{}", "a".repeat(MAX_REPOSITORY_GIT_PROGRAM_BYTES));
    let cut = PermissionRequest::new(1, "shell.run git fetch")
        .expect("a label")
        .showing_repository_git_programs(vec![long], false);
    assert!(cut.repository_git_programs()[0].len() <= MAX_REPOSITORY_GIT_PROGRAM_BYTES);
    assert!(cut.repository_git_programs_incomplete());

    let many = vec!["x".repeat(MAX_REPOSITORY_GIT_PROGRAM_BYTES - 1); 40];
    let capped = PermissionRequest::new(1, "shell.run git fetch")
        .expect("a label")
        .showing_repository_git_programs(many, false);
    assert!(capped.repository_git_programs_incomplete());
    assert!(
        capped
            .repository_git_programs()
            .last()
            .is_some_and(|line| line.ends_with("more not shown"))
    );
    let total: usize = capped.repository_git_programs().iter().map(String::len).sum();
    assert!(total <= MAX_REPOSITORY_GIT_PROGRAMS_BYTES + 32);

    let scanned_partly = PermissionRequest::new(1, "shell.run git fetch")
        .expect("a label")
        .showing_repository_git_programs(Vec::new(), true);
    assert!(scanned_partly.repository_git_programs_incomplete());
}
