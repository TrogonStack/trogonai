#![allow(clippy::expect_used)]

//! What a call reports on its way out, besides its answer.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use trogonai_harness_contracts::{
    AllowAll, PermissionMode, PermissionTarget, SelectedDynamicTool, Tool, ToolContext, ToolError, ToolObservations,
    ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_tooling::{Dispatcher, Registry};
use trogonai_harness_types::{
    SessionId, ToolCall, ToolCallId, ToolName, ToolUsage, WebFetchCompletion, WebSearchCompletion,
};

/// What the tool under test does when it is called.
enum Answer {
    /// Answers, reporting whatever it was built with.
    Reporting(Box<ToolObservations>),
    /// Fails, saying only why.
    Failing,
    /// Fails, reporting whatever it was built with on the way out.
    FailingWithReport(Box<ToolObservations>),
}

/// A tool that reports what it was built to report.
struct Reporter {
    spec: ToolSpec,
    answer: Answer,
}

impl Reporter {
    fn registered(answer: Answer) -> Arc<dyn Tool> {
        Arc::new(Self {
            spec: ToolSpec {
                name: ToolName::new("web_search").expect("static tool name"),
                description: String::new(),
                input_schema: serde_json::json!({}),
                permission_target: PermissionTarget::ToolName,
                risk: ToolRisk::ReadOnly,
                permission_category: None,
            },
            answer,
        })
    }
}

#[async_trait(?Send)]
impl Tool for Reporter {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        match &self.answer {
            Answer::Reporting(observations) => Ok(ToolOutcome {
                observations: Some(observations.clone()),
                ..ToolOutcome::text("found three results")
            }),
            Answer::Failing => Err(ToolError::Failed("the search backend went away".into())),
            Answer::FailingWithReport(observations) => Err(ToolError::Reported {
                message: "the search backend went away".into(),
                observations: observations.clone(),
            }),
        }
    }
}

fn context() -> ToolContext {
    ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(MemoryFileSystem::new()),
        session_id: SessionId::new("s1").expect("static session id"),
        call_id: ToolCallId::new("c1").expect("static call id"),
        mode: PermissionMode::Yolo,
        workspace_roots: vec![std::path::PathBuf::from("/w")],
        home: None,
        tool_result_store: None,
    }
}

fn reported(answer: Answer) -> ToolObservations {
    let registry = Registry::new().with(Reporter::registered(answer)).expect("registered");
    let dispatcher = Dispatcher::new(registry, Arc::new(AllowAll));
    let call = ToolCall::local(
        ToolCallId::new("c1").expect("static call id"),
        ToolName::new("web_search").expect("static tool name"),
        "{}".into(),
    );
    futures_executor::block_on(dispatcher.dispatch(&call, &context()))
        .observations
        .map_or_else(ToolObservations::default, |reports| *reports)
}

fn usage() -> ToolUsage {
    ToolUsage {
        input_tokens: 900,
        output_tokens: 40,
        web_search_requests: 2,
    }
}

#[test]
fn what_a_tool_spent_on_its_own_model_call_comes_back_with_its_answer() {
    // The tokens a provider-run tool burns are billed to the session that ran
    // it, and the session cannot bill for what it is never told about.
    let observations = reported(Answer::Reporting(Box::new(ToolObservations {
        usage: Some(usage()),
        ..ToolObservations::default()
    })));

    assert_eq!(observations.usage, Some(usage()));
}

#[test]
fn a_search_that_went_out_to_the_web_reports_how_many_and_how_long() {
    let completion = WebSearchCompletion {
        searches: 2,
        duration: Duration::from_millis(1200),
    };
    let observations = reported(Answer::Reporting(Box::new(ToolObservations {
        web_search: Some(completion),
        ..ToolObservations::default()
    })));

    assert_eq!(observations.web_search, Some(completion));
}

#[test]
fn a_page_that_was_fetched_reports_what_came_back() {
    let completion = WebFetchCompletion {
        url: "https://example.com/a".to_owned().into(),
        bytes: 4096,
        status: Some(200),
        duration: Duration::from_millis(300),
        cache_hit: true,
        ..WebFetchCompletion::default()
    };
    let observations = reported(Answer::Reporting(Box::new(ToolObservations {
        web_fetch: Some(completion.clone()),
        ..ToolObservations::default()
    })));

    assert_eq!(observations.web_fetch, Some(completion));
}

#[test]
fn what_a_call_asked_to_have_said_reaches_the_session_running_it() {
    // Two notices from one call, which is what the skill tool reports: the
    // context it loaded, and the candidates it could not read.
    let observations = reported(Answer::Reporting(Box::new(ToolObservations {
        context_notices: vec![
            "a skill was loaded".to_owned(),
            "one skill could not be read".to_owned(),
        ],
        ..ToolObservations::default()
    })));

    assert_eq!(observations.context_notices.len(), 2);
    assert_eq!(observations.context_notices[1], "one skill could not be read");
}

#[test]
fn a_tool_a_call_made_callable_comes_back_with_the_schema_for_it() {
    let selected = SelectedDynamicTool {
        name: ToolName::new("mcp_example_write").expect("a tool name"),
        schema_json: r#"{"name":"mcp_example_write"}"#.to_owned(),
        binding: None,
    };
    let observations = reported(Answer::Reporting(Box::new(ToolObservations {
        selected_dynamic_tool: Some(selected.clone()),
        ..ToolObservations::default()
    })));

    assert_eq!(observations.selected_dynamic_tool, Some(selected));
}

#[test]
fn a_call_that_only_answered_reports_nothing() {
    let observations = reported(Answer::Reporting(Box::default()));

    assert_eq!(observations, ToolObservations::default());
}

#[test]
fn a_call_that_failed_reports_nothing_at_all() {
    // A failure that has nothing to add says nothing, rather than an empty
    // report the session then has to tell apart from a real one.
    let observations = reported(Answer::Failing);

    assert_eq!(observations, ToolObservations::default());
}

#[test]
fn a_call_that_failed_with_something_to_say_still_says_it() {
    let observations = reported(Answer::FailingWithReport(Box::new(ToolObservations {
        context_notices: vec!["one skill could not be read".to_owned()],
        ..ToolObservations::default()
    })));

    assert_eq!(
        observations.context_notices,
        vec!["one skill could not be read".to_owned()]
    );
}

#[test]
fn a_failure_that_reported_is_still_a_failure() {
    let registry = Registry::new()
        .with(Reporter::registered(Answer::FailingWithReport(Box::default())))
        .expect("registered");
    let dispatcher = Dispatcher::new(registry, Arc::new(AllowAll));
    let call = ToolCall::local(
        ToolCallId::new("c1").expect("static call id"),
        ToolName::new("web_search").expect("static tool name"),
        "{}".into(),
    );

    let outcome = futures_executor::block_on(dispatcher.dispatch(&call, &context()));

    assert!(!outcome.is_success());
    assert!(outcome.content.contains("the search backend went away"));
}

#[test]
fn the_reports_are_independent_of_one_another() {
    // A search reports both what it cost the session in tokens and what it cost
    // in queries, and the two are read by different totals.
    let observations = reported(Answer::Reporting(Box::new(ToolObservations {
        usage: Some(usage()),
        web_search: Some(WebSearchCompletion {
            searches: 2,
            duration: Duration::from_millis(1200),
        }),
        ..ToolObservations::default()
    })));

    assert!(observations.usage.is_some());
    assert!(observations.web_search.is_some());
    assert_eq!(observations.web_fetch, None);
}

#[test]
fn a_builder_reports_the_same_thing_the_field_does() {
    let built = ToolOutcome::text("found three results")
        .reporting_usage(usage())
        .reporting_web_search(WebSearchCompletion {
            searches: 1,
            duration: Duration::ZERO,
        })
        .reporting_web_fetch(WebFetchCompletion::default());

    let reports = built.observations.expect("three reports were made");
    assert_eq!(reports.usage, Some(usage()));
    assert_eq!(reports.web_search.map(|c| c.searches), Some(1));
    assert_eq!(reports.web_fetch, Some(WebFetchCompletion::default()));
}
