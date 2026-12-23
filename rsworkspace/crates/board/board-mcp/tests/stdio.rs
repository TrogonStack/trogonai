#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
use board_runtime::test_support as common;

use anyhow::{Context, Result};
use board_domain::board::{AccessContext, Permission, Principal};
use board_runtime::{Store, access::Caller};
use board_server::{Gateway, auth::Authority};
use connectrpc::{ConnectError, ErrorCode};
use serde_json::{Value, json};
use std::{collections::BTreeSet, process::Stdio, sync::Arc, time::Duration};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use ulid::Ulid;

const ESTIMATE_ID: &str = "def_00000000000000000000000001";
const ZONES_ID: &str = "def_00000000000000000000000002";
const ZONE_A_ID: &str = "opt_00000000000000000000000001";
const ZONE_B_ID: &str = "opt_00000000000000000000000002";

struct AuthorityFixture(String);
#[async_trait::async_trait]
impl Authority for AuthorityFixture {
    async fn assignment_ids(&self) -> Result<BTreeSet<String>, ConnectError> {
        Ok(BTreeSet::from(["operator".into()]))
    }
    async fn assignment_identity(&self, store: &Store, board: &str, id: &str) -> Result<Option<Caller>, ConnectError> {
        if id == "operator" {
            self.caller(store, board, &self.0, None).await.map(Some)
        } else {
            Ok(None)
        }
    }
    async fn caller(&self, _: &Store, _: &str, bearer: &str, _: Option<&str>) -> Result<Caller, ConnectError> {
        if self.0 != bearer {
            return Err(ConnectError::new(ErrorCode::Unauthenticated, "unrecognized credential"));
        }
        Ok(Caller {
            profile_details: None,
            credential_until: None,
            can_create_board: true,
            profile: None,
            access: AccessContext {
                github: None,
                principal: Principal::Person("operator".to_owned().try_into().unwrap()),
                groups: BTreeSet::new(),
                role_cap: BTreeSet::from([
                    Permission::Read,
                    Permission::React,
                    Permission::Post,
                    Permission::Label,
                    Permission::Manage,
                ]),
                delegated_cap: None,
            },
        })
    }
}

struct Mcp {
    instructions: String,
    process: Child,
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
}

impl Mcp {
    async fn open(endpoint: &str, credential: &str) -> Result<Self> {
        Self::open_on(endpoint, credential, None).await
    }
    async fn open_on(endpoint: &str, credential: &str, default_board: Option<&str>) -> Result<Self> {
        let mut command = Command::new(env!("CARGO_BIN_EXE_board-mcp"));
        match default_board {
            Some(board) => command.env("BOARD_ID", board),
            None => command.env_remove("BOARD_ID"),
        };
        let mut process = command
            .env("BOARD_ENDPOINT", endpoint)
            .env("BOARD_TOKEN", credential)
            .env_remove("BOARD_PROFILE")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()?;
        let input = process.stdin.take().context("MCP stdin")?;
        let output = BufReader::new(process.stdout.take().context("MCP stdout")?).lines();
        let mut mcp = Self {
            instructions: String::new(),
            process,
            input,
            output,
        };
        let init=mcp.request(1,"initialize",json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"board-test","version":"1"}})).await?;
        assert_eq!(init["protocolVersion"], "2025-11-25");
        mcp.instructions = init["instructions"].as_str().context("server instructions")?.to_owned();
        mcp.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .await?;
        Ok(mcp)
    }
    async fn send(&mut self, value: Value) -> Result<()> {
        let mut bytes = serde_json::to_vec(&value)?;
        bytes.push(b'\n');
        self.input.write_all(&bytes).await?;
        self.input.flush().await?;
        Ok(())
    }
    async fn request(&mut self, id: u64, method: &str, params: Value) -> Result<Value> {
        self.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .await?;
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                let line = self.output.next_line().await?.context("MCP closed stdout")?;
                let frame: Value = serde_json::from_str(&line)?;
                if frame["id"].as_u64() == Some(id) {
                    return frame.get("result").cloned().context("MCP returned a protocol error");
                }
            }
        })
        .await?
    }
    async fn close(mut self) -> Result<()> {
        drop(self.input);
        let status = tokio::time::timeout(Duration::from_secs(5), self.process.wait()).await??;
        anyhow::ensure!(status.success(), "MCP exited unsuccessfully");
        Ok(())
    }
}

#[tokio::test]
async fn stdio_discovery_and_authorized_tools_use_real_gateway_and_jetstream() -> Result<()> {
    let broker = common::Server::start().await;
    let fixture = Arc::new(AuthorityFixture(Ulid::generate().to_string()));
    let gateway = Gateway {
        store: Store::open(broker.jetstream().await).await?,
        auth: fixture.clone(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let service = tokio::spawn(async move { axum::serve(listener, gateway.router()).await });
    let mut authorized = Mcp::open(&endpoint, &fixture.0).await?;
    let list = authorized.request(2, "tools/list", json!({})).await?;
    let tools = list["tools"].as_array().context("tool catalog")?;
    assert!(tools.iter().any(|tool| tool["name"] == "board_mutate_board"));
    assert!(tools.iter().all(|tool| tool["name"] != "board_narrow_handle"));
    let board = board_client::new_board_id();
    let created = authorized
        .request(
            3,
            "tools/call",
            json!({"name":"board_mutate_board","arguments":{"boardId":board,"createName":"MCP board"}}),
        )
        .await?;
    assert_ne!(created["isError"], true);
    assert!(
        created["structuredContent"]["cursor"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
    let params = json!({"name":"board_get_board","arguments":{"boardId":board}});
    let read = authorized.request(4, "tools/call", params.clone()).await?;
    assert_eq!(read["structuredContent"]["name"], "MCP board");
    let boards = authorized
        .request(90, "tools/call", json!({"name":"board_list_boards","arguments":{}}))
        .await?;
    assert_eq!(
        boards["structuredContent"]["boards"],
        json!([{"id": board, "name": "MCP board"}]),
        "{boards}"
    );
    for name in [
        "board_create_issue",
        "board_change_message_reaction",
        "board_prepare_issue_clone",
        "board_clone_issue",
        "board_update_issue",
        "board_close_issue",
        "board_reopen_issue",
        "board_propose_issue_suggestion",
        "board_list_issue_suggestions",
        "board_approve_issue_suggestion",
        "board_dismiss_issue_suggestion",
        "board_search_issues",
        "board_list_issue_comments",
        "board_get_issue_comment",
        "board_update_issue_comment",
        "board_delete_issue_comment",
        "board_get_board_event",
        "board_list_milestone_labels",
        "board_get_repository_board",
        "board_create_issue_artifact",
        "board_get_issue_artifact",
        "board_get_artifact_media",
        "board_list_issue_artifacts",
        "board_update_issue_artifact",
        "board_delete_issue_artifact",
    ] {
        assert!(tools.iter().any(|tool| tool["name"] == name), "missing {name}");
    }
    let post = authorized
        .request(
            82,
            "tools/call",
            json!({"name":"board_write_message","arguments":{
                "boardId":board,"post":{"channel":"general","content":{"markdown":"Message to react to"}}
            }}),
        )
        .await?;
    let root = &post["structuredContent"]["threadId"];
    let reaction = authorized
        .request(
            83,
            "tools/call",
            json!({"name":"board_change_message_reaction","arguments":{
                "boardId":board,"threadId":root,"messageId":root,"emoji":"rocket"
            }}),
        )
        .await?;
    assert_eq!(reaction["structuredContent"]["reactions"][0]["emoji"], "rocket");
    let issue=authorized.request(5,"tools/call",json!({"name":"board_create_issue","arguments":{"boardId":board,"channel":"work","title":"Investigate cold starts","labels":["latency"]}})).await?;
    assert_ne!(issue["isError"], true);
    assert!(
        issue["structuredContent"]["id"]
            .as_str()
            .is_some_and(|id| id.starts_with("iss_"))
    );
    assert!(
        issue["structuredContent"]["threadId"]
            .as_str()
            .is_some_and(|id| id.starts_with("thr_"))
    );
    let number = issue["structuredContent"]["number"].clone();
    assert_eq!(number, "1");
    let prepared = authorized.request(80,"tools/call",json!({"name":"board_prepare_issue_clone","arguments":{"boardId":board,"issueId":"1","destinationBoardId":board}})).await?;
    let mut draft = prepared["structuredContent"].clone();
    assert_eq!(draft["draft"]["title"], "Investigate cold starts");
    draft["draft"]["title"] = json!("MCP clone");
    draft["draft"]["idempotencyKey"] = json!("clone-mcp");
    let copy = authorized
        .request(81, "tools/call", json!({"name":"board_clone_issue","arguments":draft}))
        .await?;
    assert_eq!(copy["structuredContent"]["title"], "MCP clone");
    let results = authorized
        .request(
            6,
            "tools/call",
            json!({"name":"board_search_issues","arguments":{"boardId":board,"query":"label:latency cold"}}),
        )
        .await?;
    assert_eq!(results["structuredContent"]["issues"][0]["number"], number);
    let artifact = authorized
        .request(
            7,
            "tools/call",
            json!({"name":"board_create_issue_artifact","arguments":{
        "boardId":board,"issueId":"1","kind":"ISSUE_ARTIFACT_KIND_PLAN","name":"Rollout","body":"Verify service",
        "attachments":[{"name":"status.gif","content":"R0lGODlh"}]}}),
        )
        .await?;
    assert_eq!(artifact["structuredContent"]["number"], "1");
    let media = authorized.request(70, "tools/call", json!({"name":"board_get_artifact_media","arguments":{
        "boardId":board,"issueId":"1","artifactNumber":"1","revision":"1","mediaId":artifact["structuredContent"]["attachments"][0]["id"]}})).await?;
    assert_eq!(media["structuredContent"]["content"], "R0lGODlh");
    let read = authorized
        .request(
            8,
            "tools/call",
            json!({"name":"board_get_issue_artifact","arguments":{
        "boardId":board,"issueId":"1","artifactNumber":"1"}}),
        )
        .await?;
    assert_eq!(read["structuredContent"]["body"], "Verify service");
    let changed = authorized
        .request(
            9,
            "tools/call",
            json!({"name":"board_update_issue_artifact","arguments":{
        "boardId":board,"issueId":"1","artifactNumber":"1","ifRevision":"1","body":"Service verified"}}),
        )
        .await?;
    assert_eq!(changed["structuredContent"]["revision"], "2");
    let page = authorized
        .request(
            10,
            "tools/call",
            json!({"name":"board_list_issue_artifacts","arguments":{"boardId":board,"issueId":"1"}}),
        )
        .await?;
    assert_eq!(page["structuredContent"]["artifacts"][0]["body"], "Service verified");
    let removed = authorized
        .request(
            11,
            "tools/call",
            json!({"name":"board_delete_issue_artifact","arguments":{
        "boardId":board,"issueId":"1","artifactNumber":"1","ifRevision":"2"}}),
        )
        .await?;
    assert_eq!(removed["structuredContent"]["revision"], "3");
    let suggestion = authorized
        .request(
            12,
            "tools/call",
            json!({"name":"board_propose_issue_suggestion","arguments":{
        "boardId":board,"issueId":"1","action":{"addLabel":"investigate"}}}),
        )
        .await?;
    assert_eq!(suggestion["structuredContent"]["state"], "pending");
    let approved = authorized
        .request(
            13,
            "tools/call",
            json!({"name":"board_approve_issue_suggestion","arguments":{
        "boardId":board,"issueId":"1","id":suggestion["structuredContent"]["id"]}}),
        )
        .await?;
    assert_eq!(approved["structuredContent"]["state"], "approved");
    assert_eq!(approved["structuredContent"]["issueEventRevision"], "2");
    let reply = authorized.request(25,"tools/call",json!({"name":"board_write_message","arguments":{"boardId":board,"threadId":issue["structuredContent"]["threadId"],"reply":{"content":{"markdown":"Review complete"}}}})).await?;
    let message = &reply["structuredContent"]["messageId"];
    let cursor = &reply["structuredContent"]["cursor"];
    let read = authorized
        .request(
            26,
            "tools/call",
            json!({"name":"board_get_issue_comment","arguments":{"boardId":board,"commentId":message}}),
        )
        .await?;
    assert_eq!(
        read["structuredContent"]["message"]["content"]["markdown"],
        "Review complete"
    );
    let item = authorized
        .request(
            27,
            "tools/call",
            json!({"name":"board_get_board_event","arguments":{"boardId":board,"cursor":cursor}}),
        )
        .await?;
    assert_eq!(item["structuredContent"]["kind"], "message.posted");
    let saved = authorized
        .request(
            28,
            "tools/call",
            json!({
                "name":"board_save_tenant_issue_definition",
                "arguments":{"id":ESTIMATE_ID,"definition":{"name":"Estimate","field":{"number":{}}}}
            }),
        )
        .await?;
    assert_eq!(saved["structuredContent"]["revision"], "1");
    let updated = authorized
        .request(
            29,
            "tools/call",
            json!({
                "name":"board_update_issue",
                "arguments":{"boardId":board,"issueId":"1","patch":{"tenantFields":{ESTIMATE_ID:{"number":3}}}}
            }),
        )
        .await?;
    assert_eq!(
        updated["structuredContent"]["tenantFieldNames"][ESTIMATE_ID],
        "Estimate"
    );
    let schema = authorized
        .request(
            30,
            "tools/call",
            json!({
                "name":"board_list_tenant_issue_definitions","arguments":{"boardId":board,"channel":"work"}
            }),
        )
        .await?;
    assert_eq!(schema["structuredContent"]["entries"][0]["id"], ESTIMATE_ID);
    let definition = authorized.request(31,"tools/call",json!({"name":"board_save_tenant_issue_definition","arguments":{"id":ZONES_ID,
        "definition":{"name":"Zones","field":{"multiSelect":{"options":[{"id":ZONE_A_ID,"name":"A","color":"aa0000"},{"id":ZONE_B_ID,"name":"B","color":"00bb00"}]}}}}})).await?;
    assert_eq!(
        definition["structuredContent"]["field"]["multiSelect"]["options"][1]["id"],
        ZONE_B_ID
    );
    let selected = authorized
        .request(
            32,
            "tools/call",
            json!({"name":"board_update_issue","arguments":{"boardId":board,"issueId":"1",
        "patch":{"tenantFields":{ZONES_ID:{"multiSelect":{"values":[ZONE_B_ID,ZONE_A_ID]}}}}}}),
        )
        .await?;
    assert_eq!(
        selected["structuredContent"]["tenantFields"][ZONES_ID]["multiSelect"]["values"],
        json!([ZONE_A_ID, ZONE_B_ID])
    );
    let matches = authorized.request(33,"tools/call",json!({"name":"board_discover_issues","arguments":{"filter":{"tenantFields":{ZONES_ID:{"multiSelect":{"values":[ZONE_B_ID]}}}}}})).await?;
    assert_eq!(matches["structuredContent"]["issues"][0]["boardId"], board);
    let mut defaulted = Mcp::open_on(&endpoint, &fixture.0, Some(&board)).await?;
    assert!(defaulted.instructions.contains(&format!("default board is `{board}`")));
    assert!(authorized.instructions.contains("no default board"));
    let list = defaulted.request(2, "tools/list", json!({})).await?;
    let claim = list["tools"]
        .as_array()
        .and_then(|tools| tools.iter().find(|tool| tool["name"] == "board_claim_next"))
        .context("claim tool")?;
    assert!(claim["description"].as_str().is_some_and(|d| d.contains("lease epoch")));
    assert!(
        claim["inputSchema"]["properties"]["boardId"]["description"]
            .as_str()
            .is_some_and(|d| d.contains(&format!("defaults to `{board}`")))
    );
    assert!(
        claim["inputSchema"]["properties"]["channel"]["description"]
            .as_str()
            .is_some_and(|d| d.contains("Required"))
    );
    let found = defaulted
        .request(3, "tools/call", json!({"name":"board_get_board","arguments":{}}))
        .await?;
    assert_eq!(found["structuredContent"]["name"], "MCP board");
    assert!(
        found["structuredContent"]["channels"]
            .as_array()
            .is_some_and(|c| !c.is_empty())
    );
    let no_channel = defaulted
        .request(
            4,
            "tools/call",
            json!({"name":"board_claim_next","arguments":{"waitMs":"0"}}),
        )
        .await?;
    assert_eq!(no_channel["isError"], true);
    let message = no_channel["structuredContent"]["error"].as_str().unwrap_or_default();
    assert!(
        message.contains("invalid channel path") && message.contains("channel `*`"),
        "{message}"
    );
    // The default board reached the server: nothing rejected the call locally for its board ID.
    let no_lease = defaulted
        .request(
            5,
            "tools/call",
            json!({"name":"board_claim_next","arguments":{"channel":"work","waitMs":"0"}}),
        )
        .await?;
    assert_eq!(no_lease["isError"], true, "{no_lease}");
    let no_lease_error = no_lease["structuredContent"]["error"].as_str().unwrap_or_default();
    assert!(
        no_lease_error.contains("leaseMs is required") && !no_lease_error.contains("internal"),
        "{no_lease}"
    );
    // A channel with no ready task is not an error: the call returns without a claim.
    let empty = defaulted
        .request(
            7,
            "tools/call",
            json!({"name":"board_claim_next","arguments":{"channel":"work","waitMs":"0","leaseMs":"30000"}}),
        )
        .await?;
    assert_ne!(empty["isError"], true, "{empty}");
    assert!(
        empty["structuredContent"].get("claimed").is_none_or(Value::is_null),
        "{empty}"
    );
    // An empty board ID still means the caller's own dashboard views, not the default board.
    let views = defaulted
        .request(6, "tools/call", json!({"name":"board_list_issue_views","arguments":{}}))
        .await?;
    assert_ne!(views["isError"], true, "{views}");
    let no_board = authorized
        .request(
            34,
            "tools/call",
            json!({"name":"board_claim_next","arguments":{"channel":"work"}}),
        )
        .await?;
    assert_eq!(no_board["isError"], true);
    let message = no_board["structuredContent"]["error"].as_str().unwrap_or_default();
    assert!(
        message.contains("boardId is required") && message.contains("BOARD_ID"),
        "{message}"
    );
    let bad_board = authorized
        .request(
            35,
            "tools/call",
            json!({"name":"board_claim_next","arguments":{"boardId":"brd_1767225600","channel":"work"}}),
        )
        .await?;
    assert_eq!(bad_board["isError"], true);
    let message = bad_board["structuredContent"]["error"].as_str().unwrap_or_default();
    assert!(
        message.contains("`brd_` followed by 26 lowercase ULID characters"),
        "{message}"
    );
    let mut untrusted = Mcp::open(&endpoint, &Ulid::generate().to_string()).await?;
    let denied = untrusted.request(2, "tools/call", params).await?;
    assert_eq!(denied["isError"], true);
    assert!(denied["structuredContent"].get("name").is_none());
    authorized.close().await?;
    defaulted.close().await?;
    untrusted.close().await?;
    service.abort();
    Ok(())
}
