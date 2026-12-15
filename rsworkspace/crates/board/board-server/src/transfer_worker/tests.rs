use anyhow::Result;
use board_domain::{
    board::{AccessContext, BoardAction, Permission, Principal},
    issue::{IssueStatus, NewIssue},
};
use board_runtime::{
    access::Caller,
    issue_relationships::BoardCallers,
    issues::transfers::test_hook::{CrashAfter, INTERRUPT},
    test_support::Server,
};
use tokio::time::{Duration, sleep, timeout};

use super::*;

struct Credentials(Caller);

impl BoardCallers for Credentials {
    async fn caller(&self, _: &str) -> Result<Option<Caller>> {
        Ok(Some(self.0.clone()))
    }
}

#[tokio::test]
async fn expired_arrival_reaches_a_durable_rejection_while_the_source_peer_is_offline() -> Result<()> {
    let source_id = "brd-01jd0000000000000000000050";
    let destination_id = "brd-01jd0000000000000000000051";
    let source_broker = Server::start_dedicated().await;
    let destination_broker = Server::start().await;
    let source_js = source_broker.jetstream().await;
    let destination_js = destination_broker.jetstream().await;
    let destination = Store::open(destination_js.clone()).await?;
    let source = Store::open(source_js.clone()).await?;
    let worker = Caller {
        access: AccessContext {
            principal: Principal::Person("operator".to_owned().try_into()?),
            github: None,
            groups: Default::default(),
            role_cap: [Permission::Read, Permission::Post, Permission::Manage].into(),
            delegated_cap: None,
        },
        profile_details: None,
        credential_until: None,
        profile: None,
        can_create_board: true,
    };
    source
        .mutate_board(source_id, &worker, BoardAction::Create { name: "source".into() })
        .await?;
    destination
        .mutate_board(
            destination_id,
            &worker,
            BoardAction::Create {
                name: "destination".into(),
            },
        )
        .await?;
    let issue = source
        .create_issue(
            source_id,
            &worker,
            NewIssue {
                title: "offline peer".into(),
                channel: "dev".parse()?,
                body: String::new(),
                status: IssueStatus::Todo,
                labels: Default::default(),
                assignees: Default::default(),
                fields: Default::default(),
                issue_type: None,
                milestone: None,
                tenant: Default::default(),
            },
            None,
        )
        .await?;
    let routed = source.with_board_routes([(destination_id.to_owned(), destination_js.clone())])?;
    let error = INTERRUPT
        .scope(
            CrashAfter::Permit,
            routed.transfer_issue(
                source_id,
                &Credentials(worker),
                &issue.id,
                destination_id,
                None,
                "offline",
            ),
        )
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("simulated transfer interruption"),
        "{error:#}"
    );
    assert_eq!(
        destination
            .board_state(destination_id)
            .await?
            .outstanding_transfer_permits()
            .count(),
        1
    );
    drop(routed);
    let source_address = source_broker.address();
    drop(source_broker);
    assert!(!board_runtime::test_support::accepts_connections(&source_address).await);
    let restarted = Store::open(destination_js.clone())
        .await?
        .with_board_routes([(source_id.to_owned(), source_js)])?;
    let (stop, stopped) = oneshot::channel();
    let task = tokio::spawn(run(restarted, stopped));
    let result = timeout(Duration::from_secs(60), async {
        loop {
            if destination
                .board_state(destination_id)
                .await?
                .outstanding_transfer_permits()
                .next()
                .is_none()
            {
                let subject = format!("trogonai.board.v1.events.{destination_id}.issue.issues");
                let record = destination_js
                    .get_stream("BOARD_EVENTS")
                    .await?
                    .get_last_raw_message_by_subject(&subject)
                    .await?;
                assert_eq!(
                    record.headers.get("Trogon-Event-Type").map(|value| value.as_str()),
                    Some("issue.transfer_rejected")
                );
                return Ok::<(), anyhow::Error>(());
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await;
    let _ = stop.send(());
    task.await?;
    result??;
    Ok(())
}
