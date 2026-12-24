use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use buffa::MessageField;
use tokio::net::UnixStream;
use tokio::process::{Child, Command};
use tokio::sync::oneshot;
use tokio::time::{sleep, timeout};
use trogon_std::env::{ReadEnv, SystemEnv};
use trogonai_proto::rex::v1::__buffa::oneof::layout_node::Node;
use trogonai_proto::rex::v1::{
    BlockSpec, GetHostStatusRequest, GetHostStatusResponse, LayoutNode, ListBlocksRequest, ListBlocksResponse,
    OpenPaneRequest, OpenPaneResponse, OpenSessionRequest, OpenSessionResponse, OpenWindowRequest, OpenWindowResponse,
    ProjectionState, RequestContext, SplitDirection, SplitSide,
};

use super::{
    Adapter, AdapterMethod, BOUND, call, call_error, call_result, connect, error_info, settings, startup_server,
    subject, wait_for_discovery, wait_for_sessions,
};

struct IsolatedRex {
    binary: PathBuf,
    home: tempfile::TempDir,
}

impl IsolatedRex {
    fn new() -> Self {
        let binary = PathBuf::from(
            SystemEnv
                .var_os("REX_TEST_BIN")
                .expect("set REX_TEST_BIN to an absolute Rex path"),
        );
        assert!(binary.is_absolute());
        Self {
            binary,
            home: tempfile::tempdir().expect("isolated Rex home"),
        }
    }

    fn socket(&self) -> PathBuf {
        self.home.path().join("rex.sock")
    }

    fn endpoint(&self) -> String {
        format!("unix://{}", self.socket().display())
    }

    fn command(&self) -> Command {
        let home = self.home.path();
        let mut command = Command::new(&self.binary);
        command
            .env_clear()
            .env("HOME", home)
            .env("TMPDIR", home)
            .env("PATH", "/usr/bin:/bin")
            .env("SHELL", "/bin/sh")
            .current_dir(home)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        command
    }

    async fn start(&self) -> Child {
        let mut child = self
            .command()
            .args(["server", "run", "--no-fs", "--listen", &self.endpoint(), "--state-dir"])
            .arg(self.home.path().join("state"))
            .spawn()
            .expect("launch isolated Rex");
        timeout(BOUND, async {
            while UnixStream::connect(self.socket()).await.is_err() {
                assert!(child.try_wait().expect("Rex status").is_none(), "Rex failed to start");
                sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("Rex socket");
        child
    }

    async fn stop(&self, mut child: Child) {
        timeout(BOUND, async {
            let stopped = self
                .command()
                .args(["--autostart=false", "-S", &self.endpoint(), "server", "stop"])
                .status()
                .await
                .expect("stop isolated Rex");
            assert!(stopped.success());
            assert!(child.wait().await.expect("Rex exit").success());
        })
        .await
        .expect("Rex shutdown");
    }
}

async fn live(client: &async_nats::Client, previous: Option<&str>) -> GetHostStatusResponse {
    let status = timeout(BOUND, async {
        loop {
            if let Ok(status) = call_result::<_, GetHostStatusResponse>(
                client,
                subject(AdapterMethod::GetHostStatus),
                &GetHostStatusRequest::default(),
            )
            .await
                && status.projection_state == Some(ProjectionState::LIVE.into())
                && status
                    .rex_instance_id
                    .as_deref()
                    .is_some_and(|id| !id.is_empty() && Some(id) != previous)
            {
                break status;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("live Rex instance");
    let info = wait_for_discovery(client, status.rex_instance_id.as_deref().expect("instance")).await;
    assert!(status.host_id.as_deref().is_some_and(|id| !id.is_empty()));
    assert_eq!(info["metadata"]["host_id"].as_str(), status.host_id.as_deref());
    status
}

fn shell() -> LayoutNode {
    LayoutNode {
        node: Some(Node::Block(Box::new(BlockSpec {
            flavor: Some("com.superlogical.terminal.shell".to_owned()),
            ..Default::default()
        }))),
    }
}

fn session_subject(session: &str, method: AdapterMethod) -> String {
    let key = session.strip_prefix("session:").expect("session key");
    format!("rex.v1.host.host-a.requests.agent.build-agent.session.{key}.RexAdapter.{method}")
}

async fn verify_creates(client: &async_nats::Client, session: &str) -> Vec<String> {
    let target = |method| session_subject(session, method);
    let window = OpenWindowRequest {
        session_id: Some(session.to_owned()),
        layout: MessageField::some(shell()),
        idempotency_key: Some("create".to_owned()),
        ..Default::default()
    };
    let opened: OpenWindowResponse = call(client, target(AdapterMethod::OpenWindow), &window).await;
    let replay: OpenWindowResponse = call(client, target(AdapterMethod::OpenWindow), &window).await;
    assert!(opened.window_id.is_some() && opened.window_id == replay.window_id);
    assert_eq!(opened.block_ids.len(), 1);
    let pane = OpenPaneRequest {
        session_id: Some(session.to_owned()),
        anchor_id: opened.block_ids.first().cloned(),
        direction: Some(SplitDirection::Vertical.into()),
        side: Some(SplitSide::After.into()),
        layout: MessageField::some(shell()),
        idempotency_key: Some("create".to_owned()),
        ..Default::default()
    };
    let mut blocks = opened.block_ids;
    let opened: OpenPaneResponse = call(client, target(AdapterMethod::OpenPane), &pane).await;
    let replay: OpenPaneResponse = call(client, target(AdapterMethod::OpenPane), &pane).await;
    assert_eq!(opened.block_ids.len(), 1);
    assert!(opened.block_ids == replay.block_ids);
    blocks.extend(opened.block_ids);
    blocks
}

#[tokio::test]
#[ignore = "requires a Rex API revision 31 binary; run with `mise run rex:recovery-test`"]
async fn isolated_rex_replays_keyed_creates_and_recovers_after_restart() {
    let broker = startup_server().await;
    let rex = IsolatedRex::new();
    let first = rex.start().await;
    let adapter = timeout(BOUND, Adapter::connect(settings(&broker, rex.socket())))
        .await
        .expect("connect deadline")
        .expect("adapter");
    let (stop, stopped) = oneshot::channel();
    let task = tokio::spawn(async move {
        adapter
            .run_until(async {
                let _ = stopped.await;
            })
            .await
    });
    let client = connect(&broker, "agent.build-agent").await;
    let before = live(&client, None).await;
    let request = OpenSessionRequest {
        context: MessageField::some(RequestContext {
            state_epoch: before.state_epoch.clone(),
            ..Default::default()
        }),
        idempotency_key: Some("create".to_owned()),
        ..Default::default()
    };
    let opened: OpenSessionResponse = call(&client, subject(AdapterMethod::OpenSession), &request).await;
    let replay: OpenSessionResponse = call(&client, subject(AdapterMethod::OpenSession), &request).await;
    let session = opened.session_id.as_deref().expect("session");
    assert!(replay.session_id.as_deref() == Some(session));
    let other = connect(&broker, "agent.other").await;
    let distinct: OpenSessionResponse = call(
        &other,
        "rex.v1.host.host-a.requests.agent.other.RexAdapter.OpenSession".to_owned(),
        &request,
    )
    .await;
    let second_session = distinct.session_id.as_deref().expect("other session");
    assert!(session != second_session);
    let blocks = verify_creates(&client, session).await;
    wait_for_sessions(&client, &[session, second_session]).await;
    rex.stop(first).await;
    let second = rex.start().await;
    let after = live(&client, before.rex_instance_id.as_deref()).await;
    assert!(after.state_epoch.is_some() && after.state_epoch != before.state_epoch);
    assert!(after.host_id == before.host_id);
    let restored = wait_for_sessions(&client, &[session, second_session]).await;
    assert_eq!(restored.sessions.len(), 2);
    let inventory: ListBlocksResponse = call(
        &client,
        session_subject(session, AdapterMethod::ListBlocks),
        &ListBlocksRequest {
            session_id: Some(session.to_owned()),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(inventory.blocks.len(), blocks.len());
    for id in blocks {
        assert!(
            inventory
                .blocks
                .iter()
                .any(|block| block.block_id.as_ref() == Some(&id))
        );
    }
    // Rex may forget a create key across restarts. An old epoch must fence it.
    let stale = call_error::<_, OpenSessionResponse>(&client, subject(AdapterMethod::OpenSession), &request).await;
    assert_eq!(error_info(&stale).reason, "STATE_EPOCH_MISMATCH");
    stop.send(()).expect("shutdown");
    timeout(BOUND, task)
        .await
        .expect("shutdown deadline")
        .expect("join")
        .expect("run");
    rex.stop(second).await;
}
