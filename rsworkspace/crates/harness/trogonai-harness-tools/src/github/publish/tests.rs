use futures_executor::block_on;
use trogonai_harness_host::ExitStatus;

use crate::github::scripted::Scripted;

use super::*;

fn draft(text: &str) -> Draft {
    Draft::parse(text).expect("a draft with a title")
}

#[test]
fn a_draft_is_a_title_line_and_everything_after_it() {
    let parsed = draft("Title\n\n## Summary\nhello");
    assert_eq!(parsed.title(), "Title");
    assert_eq!(parsed.body(), "## Summary\nhello");
}

#[test]
fn an_answer_without_a_body_is_not_a_draft() {
    for text in ["Title only", "Done.", "Title only \r\n\t "] {
        assert_eq!(Draft::parse(text), Err(MalformedDraftError::MissingBody), "{text:?}");
    }
    assert_eq!(Draft::parse(" \n\t "), Err(MalformedDraftError::Empty));
    assert_eq!(Draft::parse(""), Err(MalformedDraftError::Empty));
}

#[test]
fn the_title_loses_markdown_github_shows_literally() {
    let cases = [
        (
            "## Add note probe\n\n## Summary\nbody",
            "Add note probe",
            "## Summary\nbody",
        ),
        ("**Add note probe**\n\nbody", "Add note probe", "body"),
        ("# **Add note probe**\n\nbody", "Add note probe", "body"),
        (
            "#123 Keep `code` and **part** bold\n\nbody",
            "#123 Keep `code` and **part** bold",
            "body",
        ),
        ("**Bold** and **more**\n\nbody", "**Bold** and **more**", "body"),
        ("__init__ runs twice\n\nbody", "__init__ runs twice", "body"),
        ("####### Seven hashes\n\nbody", "####### Seven hashes", "body"),
    ];
    for (input, title, body) in cases {
        let parsed = draft(input);
        assert_eq!(parsed.title(), title, "{input:?}");
        assert_eq!(parsed.body(), body, "{input:?}");
    }
}

#[test]
fn a_title_that_is_only_markdown_is_refused() {
    assert_eq!(
        Draft::parse("##\n\n## Summary\nbody"),
        Err(MalformedDraftError::MarkdownOnlyTitle)
    );
    assert_eq!(
        Draft::parse("**  **\n\nbody"),
        Err(MalformedDraftError::MarkdownOnlyTitle)
    );
}

#[test]
fn the_outer_padding_goes_and_the_body_markdown_stays() {
    let parsed = draft(" \r\n  Title with space  \r\n\r\n  - one\r\n  - two\r\n\n");
    assert_eq!(parsed.title(), "Title with space");
    assert_eq!(parsed.body(), "- one\r\n  - two");
}

#[test]
fn a_leading_blank_line_leaves_the_title_on_the_first_line_that_has_one() {
    let parsed = draft("\n\nTitle\nbody");
    assert_eq!(parsed.title(), "Title");
    assert_eq!(parsed.body(), "body");
}

#[test]
fn each_workflow_creates_its_own_kind_of_artifact() {
    for (workflow, expected) in [(Workflow::PullRequest, "pr"), (Workflow::Issue, "issue")] {
        let command = publish_command(workflow, &draft("A title\nBody text"));
        assert_eq!(command.program, "gh");
        assert_eq!(
            command.args,
            [expected, "create", "--title", "A title", "--body", "Body text"],
        );
    }
}

#[test]
fn a_missing_gh_is_something_the_user_can_act_on_rather_than_an_error() {
    let host = Scripted::new(vec![Err(ProcessError::NotFound("gh".to_owned()))]);
    assert_eq!(
        block_on(publish(&host, Workflow::Issue, &draft("Title\n\nBody"))).expect("a refusal"),
        Published::Refused {
            reason: "gh CLI not found in PATH".to_owned(),
        },
    );
}

#[test]
fn a_host_that_cannot_spawn_at_all_is_not_reported_as_a_refused_draft() {
    let host = Scripted::new(vec![Err(ProcessError::SpawnFailed("no fork".to_owned()))]);
    assert!(block_on(publish(&host, Workflow::Issue, &draft("Title\n\nBody"))).is_err());
}

#[test]
fn a_failure_is_reported_in_ghs_own_words_when_it_offers_any() {
    assert_eq!(
        outcome(&ended(ExitStatus::Code(1), "ignored", " \nfailed to create\n ")),
        Published::Refused {
            reason: "failed to create".to_owned(),
        },
    );
    assert_eq!(
        outcome(&ended(ExitStatus::Code(1), "ignored", " \n\t ")),
        Published::Refused {
            reason: "gh command failed".to_owned(),
        },
    );
}

#[test]
fn a_gh_killed_by_a_signal_is_a_refusal_and_not_a_crash() {
    assert_eq!(
        outcome(&ended(ExitStatus::Signal(9), "", "")),
        Published::Refused {
            reason: "gh command failed".to_owned(),
        },
    );
}

#[test]
fn a_success_carries_the_url_gh_printed_or_says_so_plainly() {
    assert_eq!(
        outcome(&ended(
            ExitStatus::Code(0),
            " \nhttps://github.com/example/project/pull/1\n ",
            "",
        )),
        Published::Created {
            detail: "https://github.com/example/project/pull/1".to_owned(),
        },
    );
    assert_eq!(
        outcome(&ended(ExitStatus::Code(0), " \n\t ", "")),
        Published::Created {
            detail: "created successfully".to_owned(),
        },
    );
}

fn ended(status: ExitStatus, stdout: &str, stderr: &str) -> ProcessOutput {
    Scripted::ended(status, stdout, stderr).expect("a completed process")
}
