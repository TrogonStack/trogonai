use futures_executor::block_on;
use serde_json::json;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_mcp::runtime::SearchResult;
use trogonai_harness_types::{SessionId, ToolCallId};

use super::*;

fn context(files: MemoryFileSystem) -> ToolContext {
    ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(files),
        session_id: SessionId::new("s1").expect("static session id"),
        call_id: ToolCallId::new("c1").expect("static call id"),
        mode: PermissionMode::Yolo,
        workspace_roots: vec![PathBuf::from("/work")],
        home: Some(PathBuf::from("/home/dev")),
        tool_result_store: None,
    }
}

fn skill_file(name: &str, description: &str) -> String {
    format!("---\nname: {name}\ndescription: {description}\n---\n\nBody of {name}.\n")
}

#[test]
fn decoder_owns_one_bounded_prepared_query() {
    let input = decode(&json!({"query":"send an email"})).expect("decoded");
    assert_eq!(input.query, "send an email");
    assert_eq!(input.prepared.raw(), "send an email");
    assert_eq!(input.prepared.tokens().count(), 3);
}

#[test]
fn decoder_accepts_optional_exact_server_scope() {
    let input = decode(&json!({"query":"list production monitors","server":"datadog"})).expect("decoded");
    assert_eq!(input.query, "list production monitors");
    assert_eq!(input.server.as_deref(), Some("datadog"));
    assert_eq!(input.request().kind, Kind::Mcp);
}

#[test]
fn decoder_rejects_a_missing_or_empty_task() {
    for args in [json!({}), json!({"query":""})] {
        let message = decode(&args).expect_err("rejected");
        assert!(message.contains("query"));
    }
}

#[test]
fn presentation_names_an_exact_server_scope() {
    let presentation = presentation_for(&json!({"server":"clerk","query":"list sdk snippets"}));
    assert_eq!(presentation.label_arg_kind, LabelArgKind::Name);
    assert_eq!(presentation.label_arg_default, "clerk");
}

#[test]
fn combined_projection_merges_skill_and_mcp_metadata() {
    let skills = r#"{"skills":[{"name":"mail-helper","description":"Send email","location":"/skills/mail-helper"}],"count":1,"total_matches":2,"more_available":true,"next_cursor":"c1:s:1:1:1"}"#;
    let mcp = r#"{"tools":[{"name":"mcp_mail_send","server":"mail","description":"Send email"}],"count":1,"total_matches":3,"more_available":true,"next_cursor":"c1:m:1:1:1","authentication_required":{"server":"TOKEN=runtime-auth-secret","message":"authenticate"}}"#;
    let output = combine_projected(skills, mcp, 4096).expect("combined");
    let parsed: Value = serde_json::from_str(&output).expect("json");
    assert_eq!(parsed["skills"].as_array().unwrap().len(), 1);
    assert_eq!(parsed["skills"][0]["name"].as_str(), Some("mail-helper"));
    assert_eq!(parsed["mcp_tools"].as_array().unwrap().len(), 1);
    assert_eq!(parsed["mcp_tools"][0]["name"].as_str(), Some("mcp_mail_send"));
    assert_eq!(parsed["total_matches"]["skills"].as_i64(), Some(2));
    assert!(parsed.get("more_available").is_none());
    assert!(parsed.get("next_cursors").is_none());
    assert!(parsed.get("authentication_required").is_some());
}

#[test]
fn empty_search_is_marked_terminal() {
    let skills = r#"{"skills":[],"count":0,"total_matches":0,"more_available":false,"next_cursor":null}"#;
    let mcp = r#"{"tools":[],"count":0,"total_matches":0,"more_available":false,"next_cursor":null}"#;
    let output = combine_projected(skills, mcp, 4096).expect("combined");
    let parsed: Value = serde_json::from_str(&output).expect("json");
    assert_eq!(parsed["state"].as_str(), Some("no_match"));
    assert_eq!(parsed.as_object().unwrap().len(), 5);
}

#[test]
fn an_uncancelled_call_with_the_same_arguments_still_finds_the_skill() {
    let files = MemoryFileSystem::new().with_file(
        "/work/.trogonai-agent/skills/deploy/SKILL.md",
        skill_file("deploy", "Ship it to production"),
    );
    let tool = CapabilitySearchTool::new("/home/dev/.trogonai-agent/skills");

    let outcome =
        block_on(tool.call(json!({"query": "deploy"}), &context(files))).expect("an uncancelled call runs the search");

    assert!(outcome.content.contains("deploy"));
}

#[test]
fn without_skills_leaves_installed_skills_unread() {
    let files = MemoryFileSystem::new().with_file(
        "/work/.trogonai-agent/skills/deploy/SKILL.md",
        skill_file("deploy", "Ship it to production"),
    );
    let tool = CapabilitySearchTool::new("/managed/skills").without_skills();

    let outcome = block_on(tool.call(json!({"query": "deploy"}), &context(files))).expect("the search runs");
    let parsed: Value = serde_json::from_str(&outcome.content).expect("json");

    assert_eq!(parsed["skills"].as_array().map(Vec::len), Some(0));
    assert!(!outcome.content.contains("deploy"));
}

/// A catalogue whose `search` blocks until released, so a test can land a
/// cancellation while the call is genuinely in flight rather than before
/// it starts.
struct GatedCatalog {
    started: std::sync::mpsc::Sender<()>,
    proceed: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
}

#[async_trait(?Send)]
impl DynamicToolCatalog for GatedCatalog {
    async fn search(
        &self,
        _query: &str,
        _limit: usize,
        _access: Access<'_>,
        _cancel: Option<&CancelToken>,
    ) -> Result<SearchResult, RuntimeError> {
        self.started.send(()).expect("test still listening");
        self.proceed
            .lock()
            .expect("not poisoned")
            .recv()
            .expect("test still holding the sender");
        Ok(SearchResult::default())
    }

    async fn schema_for(
        &self,
        _name: &str,
        _access: Access<'_>,
        _cancel: Option<&CancelToken>,
    ) -> Result<Option<trogonai_harness_mcp::runtime::ToolSchemaResult>, RuntimeError> {
        Ok(None)
    }
}

/// Rules out the implementation that adds `cancel` to `DynamicToolCatalog`
/// and `search_mcp` without ever consulting it once the call is under
/// way -- a token threaded through for show. A search cancelled only
/// *before* `catalog.search` is called would pass against that
/// unconsulted-token shape just as well as against a correct one, which
/// is the same vacuous-cancellation trap the top-level checks removed
/// from this file earlier were caught by, so this cancels strictly
/// *while* [`GatedCatalog::search`] is blocked instead, via the
/// `started`/`proceed` rendezvous below, with an anti-vacuity assertion
/// that cancellation has not already landed by the time the search
/// starts. Deleting the `if cancel.is_cancelled() { return
/// Err(ToolError::Cancelled); }` check `search_mcp` runs right after
/// `catalog.search` returns is what turns this test red.
#[test]
fn a_cancellation_that_lands_mid_search_stops_the_call_rather_than_finishing_it() {
    let files = MemoryFileSystem::new();
    let cancel = CancelToken::new();
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (proceed_tx, proceed_rx) = std::sync::mpsc::channel();
    let catalog = GatedCatalog {
        started: started_tx,
        proceed: std::sync::Mutex::new(proceed_rx),
    };

    let canceller_cancel = cancel.clone();
    let canceller = std::thread::spawn(move || {
        started_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the search to start");
        assert!(
            !canceller_cancel.is_cancelled(),
            "cancelling before the search reached the catalogue would prove nothing"
        );
        canceller_cancel.cancel();
        proceed_tx.send(()).expect("the search still waiting on it");
    });

    let tool = CapabilitySearchTool::new("/home/dev/.trogonai-agent/skills").with_catalog(Arc::new(catalog));
    let ctx = ToolContext {
        cancel,
        trace_parent: None,
        ..context(files)
    };

    let outcome = block_on(tool.call(json!({"query": "deploy"}), &ctx));
    canceller.join().expect("the canceller thread to finish");

    assert!(matches!(outcome, Err(ToolError::Cancelled)), "got {outcome:?}");
}
