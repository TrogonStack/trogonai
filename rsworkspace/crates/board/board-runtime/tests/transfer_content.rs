#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use board_domain::{
    board::{AccessContext, BoardAction, Grant, Grantee, Permission, Principal},
    issue::NewIssue,
    issue_form::{Answer, FormElement, FormQuestion, Input, IssueForm, Submission, Upload},
    thread::{Content, ThreadAction},
};
use board_runtime::{Store, access::Caller, issue_relationships::BoardCallers};

const A: &str = "brd_01jd0000000000000000000060";
const B: &str = "brd_01jd0000000000000000000061";
const MESSAGE: &str = "msg_01jd0000000000000000000060";

#[derive(Clone)]
struct Credentials(Caller);

impl BoardCallers for Credentials {
    async fn caller(&self, _board: &str) -> Result<Option<Caller>> {
        Ok(Some(self.0.clone()))
    }
}

fn caller(id: &str) -> Caller {
    Caller {
        access: AccessContext {
            github: None,
            principal: Principal::Person(id.to_owned().try_into().unwrap()),
            groups: BTreeSet::new(),
            role_cap: [Permission::Read, Permission::Manage, Permission::Post].into(),
            delegated_cap: None,
        },
        profile_details: None,
        credential_until: None,
        profile: None,
        can_create_board: true,
    }
}

fn issue_data(title: &str) -> NewIssue {
    NewIssue {
        title: title.into(),
        channel: "dev".parse().unwrap(),
        body: "history".into(),
        status: Default::default(),
        labels: Default::default(),
        assignees: Default::default(),
        fields: Default::default(),
        issue_type: None,
        milestone: None,
        tenant: Default::default(),
    }
}

async fn grant(
    store: &Store,
    board: &str,
    owner: &Caller,
    id: &str,
    grantee: &Caller,
    permissions: impl IntoIterator<Item = Permission>,
) -> Result<()> {
    store
        .mutate_board(
            board,
            owner,
            BoardAction::Grant(Grant {
                id: id.into(),
                pattern: "*".to_owned().try_into()?,
                grantee: Grantee::Individual(grantee.access.principal.clone()),
                permissions: permissions.into_iter().collect(),
            }),
        )
        .await?;
    Ok(())
}

async fn reply(store: &Store, who: &Caller, board: &str, issue: &str) -> Result<()> {
    store
        .write_message(
            board,
            who,
            issue,
            Some(MESSAGE.into()),
            ThreadAction::Reply {
                no_sync: None,
                reply_to: None,
                id: MESSAGE.into(),
                after: None,
                labels: Default::default(),
                content: Content {
                    markdown: "before handoff".into(),
                    ..Default::default()
                },
            },
        )
        .await?;
    Ok(())
}

#[tokio::test]
async fn a_fresh_key_retries_a_rejected_transfer_at_the_same_issue_revision() -> Result<()> {
    let source_server = common::Server::start().await;
    let destination_server = common::Server::start().await;
    let destination_js = destination_server.jetstream().await;
    let source = Store::open(source_server.jetstream().await)
        .await?
        .with_board_routes([(B.to_owned(), destination_js.clone())])?;
    let destination = Store::open(destination_js).await?;
    let owner = caller("owner");
    let guest = caller("guest");
    let callers = Credentials(guest.clone());

    source
        .mutate_board(A, &owner, BoardAction::Create { name: A.into() })
        .await?;
    destination
        .mutate_board(B, &owner, BoardAction::Create { name: B.into() })
        .await?;
    grant(
        &source,
        A,
        &owner,
        "guest-source",
        &guest,
        [Permission::Read, Permission::Post, Permission::Manage],
    )
    .await?;
    grant(&destination, B, &owner, "guest-read", &guest, [Permission::Read]).await?;

    let issue = source.create_issue(A, &guest, issue_data("Retry"), None).await?;
    reply(&source, &guest, A, &issue.thread_id).await?;
    let rejected = source
        .transfer_issue(A, &callers, &issue.id, B, Some(issue.revision), "first")
        .await
        .unwrap_err();
    assert!(
        rejected.downcast_ref::<board_runtime::access::AccessError>().is_some(),
        "{rejected:#}"
    );
    assert_eq!(source.get_issue(A, &guest, &issue.id).await?.revision, issue.revision);

    grant(
        &destination,
        B,
        &owner,
        "guest-write",
        &guest,
        [Permission::Read, Permission::Post, Permission::Manage],
    )
    .await?;
    let receipt = source
        .transfer_issue(A, &callers, &issue.id, B, Some(issue.revision), "second")
        .await?;
    assert_eq!(receipt.revision, issue.revision + 1);

    let _old = source
        .transfer_issue(A, &callers, &issue.id, B, Some(issue.revision), "first")
        .await
        .unwrap_err();
    assert_eq!(
        destination
            .read_thread(B, &guest, &issue.thread_id)
            .await?
            .messages
            .len(),
        2
    );
    assert_eq!(
        destination.get_issue(B, &guest, &issue.id).await?.revision,
        receipt.revision
    );
    Ok(())
}

#[tokio::test]
async fn a_legal_256_kib_non_ascii_form_upload_survives_an_independent_store_handoff() -> Result<()> {
    let source_server = common::Server::start_dedicated().await;
    let destination_server = common::Server::start().await;
    let destination_js = destination_server.jetstream().await;
    let source = Store::open(source_server.jetstream().await)
        .await?
        .with_board_routes([(B.to_owned(), destination_js.clone())])?;
    let destination = Store::open(destination_js.clone()).await?;
    let owner = caller("owner");
    let guest = caller("guest");
    let callers = Credentials(guest.clone());

    source
        .mutate_board(A, &owner, BoardAction::Create { name: A.into() })
        .await?;
    destination
        .mutate_board(B, &owner, BoardAction::Create { name: B.into() })
        .await?;
    grant(
        &source,
        A,
        &owner,
        "guest-source",
        &guest,
        [Permission::Read, Permission::Post, Permission::Manage],
    )
    .await?;
    grant(&destination, B, &owner, "guest-read", &guest, [Permission::Read]).await?;

    let form = IssueForm {
        id: "evidence".into(),
        revision: 0,
        name: "Evidence".into(),
        description: String::new(),
        channel: "dev".parse().unwrap(),
        default_title: "Boundary".into(),
        body: String::new(),
        labels: Default::default(),
        assignees: Default::default(),
        issue_type: None,
        milestone: None,
        elements: vec![FormElement::Question(FormQuestion {
            id: "upload".into(),
            label: "Evidence".into(),
            description: String::new(),
            required: true,
            input: Input::Upload,
            default: None,
        })],
        triage: Default::default(),
    };
    let form = source.save_issue_form(A, &guest, 0, form).await?;
    let upload = Upload {
        name: "large.bin".into(),
        content: (0..256 * 1024).map(|index| 0x80 | (index % 64) as u8).collect(),
    };
    let submission = Submission {
        form_id: form.id.clone(),
        revision: form.revision,
        title: None,
        answers: BTreeMap::from([("upload".to_owned(), Answer::Uploads(vec![upload.clone()]))]),
    };
    let issue = source
        .submit_issue_form(A, &guest, submission, Some("boundary"))
        .await?;
    assert_eq!(issue.attachments.len(), 1);
    assert_eq!(source.get_issue_attachment(A, &guest, &issue.id, 1).await?, upload);

    let rejected = source
        .transfer_issue(A, &callers, &issue.id, B, Some(issue.revision), "first")
        .await
        .unwrap_err();
    assert!(
        rejected.downcast_ref::<board_runtime::access::AccessError>().is_some(),
        "{rejected:#}"
    );
    grant(
        &destination,
        B,
        &owner,
        "guest-write",
        &guest,
        [Permission::Read, Permission::Post, Permission::Manage],
    )
    .await?;
    source
        .transfer_issue(A, &callers, &issue.id, B, Some(issue.revision), "second")
        .await?;
    let _old = source
        .transfer_issue(A, &callers, &issue.id, B, Some(issue.revision), "first")
        .await
        .unwrap_err();
    let source_address = source_server.address();
    drop(source);
    drop(source_server);
    assert!(!common::accepts_connections(&source_address).await);

    let destination = Store::open(destination_js).await?;
    assert_eq!(destination.get_issue_attachment(B, &guest, &issue.id, 1).await?, upload);
    Ok(())
}
