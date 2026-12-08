#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;

use board_domain::artifact::{ArtifactKind, ArtifactRequest, NewArtifact};

use board_domain::{
    board::{AccessContext, BoardAction, Permission, Principal},
    issue::{IssueError, NewIssue},
    issue_form::{Answer, ArtifactReference, FormElement, FormQuestion, Input, IssueForm, Submission},
};
use board_runtime::{Store, access::Caller};
use std::collections::{BTreeMap, BTreeSet};

const BOARD: &str = "brd-01jd0000000000000000000000";
fn caller(id: &str) -> Caller {
    Caller {
        profile_details: None,
        credential_until: None,
        can_create_board: true,
        profile: None,
        access: AccessContext {
            github: None,
            principal: Principal::Person(id.to_owned().try_into().unwrap()),
            groups: BTreeSet::new(),
            role_cap: [Permission::Read, Permission::Post, Permission::Manage].into(),
            delegated_cap: None,
        },
    }
}
fn element(id: &str, label: &str, input: Input, required: bool, default: Option<Answer>) -> FormElement {
    FormElement::Question(FormQuestion {
        id: id.into(),
        label: label.into(),
        description: String::new(),
        required,
        input,
        default,
    })
}
fn questionnaire() -> IssueForm {
    IssueForm {
        id: "bug".into(),
        revision: 0,
        name: "Report a bug".into(),
        description: "Provide reproduction details".into(),
        channel: "eng".parse().unwrap(),
        default_title: "Bug report".into(),
        body: "Bug report details".into(),
        labels: ["bug".into()].into(),
        assignees: ["triage".into()].into(),
        issue_type: Some("Bug".into()),
        milestone: None,
        elements: vec![
            FormElement::Instructions("Instructions for the person filing".into()),
            element("details", "What happened?", Input::Textarea, true, None),
            element(
                "version",
                "Version",
                Input::Text,
                false,
                Some(Answer::Text("latest".into())),
            ),
            element(
                "severity",
                "Severity",
                Input::Select {
                    options: vec!["minor".into(), "major".into()],
                },
                true,
                Some(Answer::Choice("minor".into())),
            ),
            element(
                "checks",
                "Checks",
                Input::MultiSelect {
                    options: vec!["reproduced".into(), "reported".into()],
                    required_options: ["reproduced".into()].into(),
                },
                true,
                None,
            ),
            element("files", "Evidence", Input::Artifacts, false, None),
            element("upload", "Upload evidence", Input::Upload, false, None),
        ],
    }
}

#[tokio::test]
async fn forms_validate_answers_pin_versions_and_recover_keyed_submissions_after_deletion() {
    let broker = common::Server::start().await;
    let js = broker.jetstream().await;
    let store = Store::open(js.clone()).await.unwrap();
    let owner = caller("owner");
    let guest = caller("visitor");
    store
        .mutate_board(
            BOARD,
            &owner,
            BoardAction::Create {
                name: "Engineering".into(),
            },
        )
        .await
        .unwrap();
    assert!(store.save_issue_form(BOARD, &guest, 0, questionnaire()).await.is_err());
    let form = store.save_issue_form(BOARD, &owner, 0, questionnaire()).await.unwrap();
    assert_eq!(form.revision, 1);
    assert_eq!(
        store.list_issue_forms(BOARD, &owner).await.unwrap(),
        std::slice::from_ref(&form)
    );
    assert!(store.list_issue_forms(BOARD, &guest).await.unwrap().is_empty());
    let mut input = Submission {
        form_id: form.id.clone(),
        revision: form.revision,
        title: None,
        answers: BTreeMap::new(),
    };
    assert!(
        store
            .submit_issue_form(BOARD, &owner, input.clone(), Some("file"))
            .await
            .is_err()
    );
    input
        .answers
        .insert("details".into(), Answer::Text("Requests time out".into()));
    input
        .answers
        .insert("checks".into(), Answer::Choices(vec!["reported".into()]));
    assert!(
        store
            .submit_issue_form(BOARD, &owner, input.clone(), Some("file"))
            .await
            .is_err()
    );
    input.answers.insert(
        "checks".into(),
        Answer::Choices(vec!["reported".into(), "reproduced".into()]),
    );
    let mut bad = input.clone();
    bad.answers.insert("severity".into(), Answer::Choice("unknown".into()));
    assert!(store.submit_issue_form(BOARD, &owner, bad, Some("file")).await.is_err());
    let upload = board_domain::issue_form::Upload {
        name: "binary.bin".into(),
        content: vec![0, 255, 128],
    };
    input
        .answers
        .insert("upload".into(), Answer::Uploads(vec![upload.clone()]));
    let (a, b) = tokio::join!(
        store.submit_issue_form(BOARD, &owner, input.clone(), Some("file")),
        store.submit_issue_form(BOARD, &owner, input.clone(), Some("file"))
    );
    let issue = a.unwrap();
    assert_eq!(issue, b.unwrap());
    assert_eq!(issue.data.title, "Bug report");
    assert_eq!(issue.data.issue_type.as_deref(), Some("Bug"));
    assert!(issue.data.labels.contains("bug"));
    assert!(issue.data.body.contains("### Severity\n\nminor"));
    assert!(issue.data.body.contains("### Version\n\nlatest"));
    assert!(issue.data.body.contains("- reported\n- reproduced"));
    assert!(!issue.data.body.contains("Instructions for"));
    let mut second = form.clone();
    second.body = "Edited template".into();
    let second = store.save_issue_form(BOARD, &owner, 1, second).await.unwrap();
    assert_eq!(second.revision, 2);
    assert!(
        store
            .submit_issue_form(BOARD, &owner, input.clone(), Some("fresh-stale"))
            .await
            .is_err()
    );
    store.delete_issue_form(BOARD, &owner, &form.id, 2).await.unwrap();
    drop(store);
    drop(js);
    let broker = broker.restart().await;
    let store = Store::open(broker.jetstream().await).await.unwrap();
    assert_eq!(store.list_issues(BOARD, &owner).await.unwrap().len(), 1);
    assert_eq!(issue.attachments.len(), 1);
    assert_eq!(
        store.get_issue_attachment(BOARD, &owner, &issue.id, 1).await.unwrap(),
        upload
    );
    assert!(store.get_issue_form(BOARD, &owner, &form.id).await.is_err());
    assert_eq!(
        store
            .submit_issue_form(BOARD, &owner, input.clone(), Some("file"))
            .await
            .unwrap(),
        issue
    );
    input.title = Some("Changed".into());
    let mismatch = store
        .submit_issue_form(BOARD, &owner, input, Some("file"))
        .await
        .unwrap_err();
    assert!(
        mismatch
            .chain()
            .any(|e| matches!(e.downcast_ref::<IssueError>(), Some(IssueError::KeyConflict)))
    );
}

#[tokio::test]
async fn submitted_artifact_references_require_live_same_channel_evidence() {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await.unwrap();
    let owner = caller("owner");
    store
        .mutate_board(
            BOARD,
            &owner,
            BoardAction::Create {
                name: "Engineering".into(),
            },
        )
        .await
        .unwrap();
    let mut form = questionnaire();
    form.elements = vec![element("evidence", "Evidence", Input::Artifacts, true, None)];
    let form = store.save_issue_form(BOARD, &owner, 0, form).await.unwrap();
    let new = |channel: &str| NewIssue {
        tenant: Default::default(),
        channel: channel.parse().unwrap(),
        title: "Evidence".into(),
        body: String::new(),
        status: Default::default(),
        assignees: Default::default(),
        labels: Default::default(),
        issue_type: None,
        milestone: None,
        fields: Default::default(),
    };
    let visible = store.create_issue(BOARD, &owner, new("eng"), None).await.unwrap();
    let hidden = store.create_issue(BOARD, &owner, new("secret"), None).await.unwrap();
    let submit = |id: &str| Submission {
        form_id: form.id.clone(),
        revision: 1,
        title: None,
        answers: [(
            "evidence".into(),
            Answer::Artifacts(vec![ArtifactReference {
                issue_id: id.into(),
                number: 1,
            }]),
        )]
        .into(),
    };
    assert!(
        store
            .submit_issue_form(BOARD, &owner, submit(&visible.id), Some("files"))
            .await
            .is_err()
    );
    assert!(
        store
            .submit_issue_form(BOARD, &owner, submit(&hidden.id), Some("files"))
            .await
            .is_err()
    );
    assert_eq!(store.list_issues(BOARD, &owner).await.unwrap().len(), 2);
    for issue in [&visible, &hidden] {
        let created = store
            .mutate_issue_artifact(
                BOARD,
                &owner,
                &issue.id,
                ArtifactRequest::Create(NewArtifact {
                    name: "Reference".into(),
                    kind: ArtifactKind::Link,
                    body: "https://example.org/guide".into(),
                }),
                None,
            )
            .await
            .unwrap();
        assert_eq!(created.version().unwrap().0, 1);
    }
    assert!(
        store
            .submit_issue_form(BOARD, &owner, submit(&hidden.id), Some("files"))
            .await
            .is_err()
    );
    let filed = store
        .submit_issue_form(BOARD, &owner, submit(&visible.id), Some("files"))
        .await
        .unwrap();
    assert!(
        filed
            .data
            .body
            .contains(&format!("/v1/boards/{BOARD}/issues/{}/artifacts/1", visible.id))
    );
    assert!(!filed.data.body.contains("https://example.org"));
}

#[tokio::test]
async fn legacy_stored_forms_import_once_into_their_form_stream() {
    let broker = common::Server::start().await;
    let js = broker.jetstream().await;
    let owner = caller("owner");
    let legacy = js
        .create_key_value(async_nats::jetstream::kv::Config {
            bucket: "board-issue-forms".into(),
            history: 1,
            ..Default::default()
        })
        .await
        .unwrap();
    let mut first = questionnaire();
    first.revision = 1;
    let mut current = first.clone();
    current.revision = 2;
    current.body = "Current template".into();
    let head = |form: &IssueForm| {
        serde_json::to_vec(&serde_json::json!({
            "revision": form.revision,
            "channel": form.channel,
            "form": form,
        }))
        .unwrap()
    };
    legacy
        .put(format!("archive.{BOARD}.bug.1"), head(&first).into())
        .await
        .unwrap();
    legacy
        .put(format!("head.{BOARD}.bug"), head(&current).into())
        .await
        .unwrap();
    let store = Store::open(js.clone()).await.unwrap();
    store
        .mutate_board(
            BOARD,
            &owner,
            BoardAction::Create {
                name: "Engineering".into(),
            },
        )
        .await
        .unwrap();

    let (listed, fetched) = tokio::join!(
        store.list_issue_forms(BOARD, &owner),
        store.get_issue_form(BOARD, &owner, "bug")
    );
    assert_eq!(listed.unwrap(), std::slice::from_ref(&current));
    assert_eq!(fetched.unwrap(), current);
    assert!(store.save_issue_form(BOARD, &owner, 1, current.clone()).await.is_err());
    let mut edited = current.clone();
    edited.body = "Edited after import".into();
    let saved = store.save_issue_form(BOARD, &owner, 2, edited).await.unwrap();
    assert_eq!(saved.revision, 3);

    let stream = js.get_stream("BOARD_EVENTS").await.unwrap();
    let subject = format!("trogonai.board.v1.events.{BOARD}.issue_form.bug");
    let mut subjects = stream.info_with_subjects(subject).await.unwrap();
    let (_, count) = futures_util::TryStreamExt::try_next(&mut subjects)
        .await
        .unwrap()
        .expect("form stream subject");
    assert_eq!(count, 2, "one import and one save on the form subject");
    assert_eq!(
        legacy.get(format!("head.{BOARD}.bug")).await.unwrap().unwrap().as_ref(),
        head(&current).as_slice(),
        "the legacy record is read, never written"
    );
}
