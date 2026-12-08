use super::*;

#[test]
fn deployed_output_receipt_preserves_the_retry_result() -> Result<()> {
    let receipt: CompletedOutputs = serde_json::from_slice(include_bytes!("fixtures/task.outputs_attached.json"))?;
    assert_eq!(receipt.issue, "thr-01jd0000000000000000000050");
    assert_eq!(receipt.principal, Principal::Person("owner".to_owned().try_into()?));
    assert_eq!(receipt.digest, [17; 32]);
    assert_eq!(receipt.numbers, [2, 5]);
    Ok(())
}

mod completion_race {
    use super::*;
    use crate::issues::LinkRequest;
    use crate::test_support::Server;
    use board_domain::board::{AccessContext, BoardAction};
    use board_domain::issue::NewIssue;
    use board_domain::thread::Content;

    const BOARD: &str = "brd-01jd0000000000000000000070";
    const TASK: &str = "thr-01jd0000000000000000000071";

    fn holder() -> Caller {
        Caller {
            access: AccessContext {
                github: None,
                principal: Principal::Person("holder".to_owned().try_into().unwrap()),
                role_cap: [Permission::Read, Permission::Post, Permission::Manage].into(),
                groups: Default::default(),
                delegated_cap: None,
            },
            profile: None,
            profile_details: None,
            credential_until: None,
            can_create_board: true,
        }
    }

    fn outputs() -> Vec<NewArtifact> {
        vec![NewArtifact {
            kind: ArtifactKind::Plan,
            name: "plan".into(),
            body: "worker plan".into(),
        }]
    }

    async fn task(store: &Store, who: &Caller, command: TaskCommand, key: &str) -> Result<()> {
        store
            .write_message(
                BOARD,
                who,
                TASK,
                Some(key.into()),
                ThreadAction::Task { command, now_ms: 0 },
            )
            .await?;
        Ok(())
    }

    async fn claimed(store: &Store, who: &Caller) -> Result<String> {
        store
            .mutate_board(BOARD, who, BoardAction::Create { name: "Race".into() })
            .await?;
        let issue = store
            .create_issue(
                BOARD,
                who,
                NewIssue {
                    channel: "eng".parse()?,
                    title: "Ship change".into(),
                    body: String::new(),
                    status: IssueStatus::Todo,
                    assignees: Default::default(),
                    labels: Default::default(),
                    fields: Default::default(),
                    issue_type: None,
                    milestone: None,
                    tenant: Default::default(),
                },
                None,
            )
            .await?;
        store
            .write_message(
                BOARD,
                who,
                TASK,
                None,
                ThreadAction::CreateTask {
                    channel: "eng".into(),
                    content: Content {
                        markdown: "Make change".into(),
                        ..Default::default()
                    },
                    labels: Default::default(),
                    needs: Default::default(),
                    assignee: Some(who.actor()),
                },
            )
            .await?;
        store
            .link_issue_work(
                BOARD,
                who,
                LinkRequest {
                    issue_id: &issue.id,
                    task_id: TASK,
                    kind: WorkKind::Execution,
                    closes_issue: true,
                    if_revision: issue.revision,
                },
                async |_, _, _| Ok(holder()),
            )
            .await?;
        task(store, who, TaskCommand::Claim { lease_ms: 60_000 }, "claim").await?;
        Ok(issue.id)
    }

    /// The command a retry builds from the claimed thread it read before the
    /// first completion committed.
    fn completion(who: &Caller, issue: &str) -> Result<CompleteTaskWithOutputs> {
        let now = now_ms()?;
        Ok(CompleteTaskWithOutputs {
            command: ThreadCommand {
                thread_id: TASK.into(),
                actor: who.actor(),
                actor_profile: None,
                actor_is_workload: false,
                can_write_locked: true,
                idempotency_key: None,
                action: ThreadAction::Task {
                    command: TaskCommand::Complete { epoch: 1 },
                    now_ms: now,
                },
            },
            outputs: TaskOutputIntent {
                issue_id: issue.into(),
                created_at_ms: now,
                linked_issue_ids: vec![issue.into()],
                outputs: outputs(),
                ..Default::default()
            },
        })
    }

    #[tokio::test]
    async fn a_completion_decided_after_the_same_completion_landed_gathers_again() -> Result<()> {
        let server = Server::start().await;
        let store = Store::open(server.jetstream().await).await?;
        let who = holder();
        let issue = claimed(&store, &who).await?;
        let retry = completion(&who, &issue)?;
        let first = store
            .complete_task_with_artifacts(BOARD, &who, &issue, TASK, 1, outputs())
            .await?;
        assert!(store.commit_task_completion(BOARD, &retry, 1).await?.is_none());
        assert_eq!(
            store
                .complete_task_with_artifacts(BOARD, &who, &issue, TASK, 1, outputs())
                .await?,
            first
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_rejected_completion_without_accepted_outputs_stays_rejected() -> Result<()> {
        let server = Server::start().await;
        let store = Store::open(server.jetstream().await).await?;
        let who = holder();
        let issue = claimed(&store, &who).await?;
        let retry = completion(&who, &issue)?;
        task(&store, &who, TaskCommand::Complete { epoch: 1 }, "plain").await?;
        let error = store.commit_task_completion(BOARD, &retry, 1).await.unwrap_err();
        assert!(
            error
                .chain()
                .any(|cause| cause.downcast_ref::<board_domain::thread::ThreadError>().is_some()),
            "{error:#}"
        );
        Ok(())
    }
}
