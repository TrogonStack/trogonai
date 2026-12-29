use super::*;
use trogonai_harness_mcp::features::tools::Limits;

fn result(content: Vec<types::ContentValue>, structured: Option<&str>) -> types::ToolCallResult {
    types::ToolCallResult {
        status: types::CallStatus::Success,
        content: content
            .into_iter()
            .map(|value| types::Content {
                value,
                annotations_json: None,
                metadata_json: None,
            })
            .collect(),
        structured_json: structured.map(str::to_owned),
        metadata_json: None,
        is_error: false,
    }
}

#[test]
fn a_catalogue_that_never_ends_is_refused() {
    let limits = Limits::default();

    let mut repeating = ToolPages::default();
    assert_eq!(
        repeating.turn(1, Some("a".to_owned())).expect("a first page"),
        Some("a".to_owned())
    );
    assert!(repeating.turn(1, Some("a".to_owned())).is_err());

    let mut endless = ToolPages::default();
    let followed = (0..1_000)
        .take_while(|page| endless.turn(1, Some(page.to_string())).is_ok())
        .count();
    assert_eq!(followed + 1, limits.max_pages);

    assert!(ToolPages::default().turn(limits.max_tools + 1, None).is_err());
    assert_eq!(
        ToolPages::default().turn(limits.max_tools, None).expect("a full page"),
        None
    );
    assert!(
        ToolPages::default()
            .turn(1, Some("c".repeat(limits.max_cursor_bytes + 1)))
            .is_err()
    );
}

#[test]
fn a_caller_without_access_never_reaches_the_host() {
    let broker = WitMcpBroker::new();
    let denied = || Access::Disabled;
    let search = DirectorySearch {
        text: "docs",
        server: None,
        limit: 1,
        detail: SearchDetail::Name,
    };
    futures_executor::block_on(async {
        assert!(
            DynamicToolCatalog::search(&broker, "docs", 1, denied(), None)
                .await
                .is_err()
        );
        assert!(broker.schema_for("mcp_docs_search", denied(), None).await.is_err());
        assert!(!broker.has("mcp_docs_search", denied()).await);
        assert!(matches!(
            broker.validate("mcp_docs_search", "{}", denied()).await,
            Ok(ValidationResult::NotAvailable)
        ));
        assert!(broker.servers(denied()).await.is_err());
        assert!(DynamicToolDirectory::search(&broker, search, denied()).await.is_err());
        assert!(broker.describe("mcp_docs_search", denied()).await.is_err());
        assert!(
            broker
                .call_with_meta("mcp_docs_search", "{}", denied(), CallMeta::default())
                .await
                .is_err()
        );
    });
}

#[test]
fn an_ended_watch_is_opened_again_and_only_a_failed_one_is_reported() {
    let broker = WitMcpBroker::new();
    broker.subscribed.set(true);
    assert!(broker.watching());

    broker.shared.watch_ended("docs", None);
    assert!(!broker.watching());
    assert!(broker.shared.notices.borrow().is_empty());

    broker.shared.watch_ended("docs", Some(&client::BrokerError::Denied));
    assert_eq!(broker.shared.unwatched.borrow().len(), 1);
    assert_eq!(broker.shared.notices.borrow().len(), 1);
}

#[test]
fn only_a_stale_or_denied_answer_gives_up_a_selection() {
    for (error, revoked) in [
        (client::BrokerError::Stale, true),
        (client::BrokerError::Denied, true),
        (client::BrokerError::Unavailable, false),
        (client::BrokerError::Overflow, false),
        (client::BrokerError::Cancelled, false),
        (client::BrokerError::Conflict, false),
    ] {
        assert_eq!(revokes_selection(&error), revoked, "{error:?}");
    }
}

#[test]
fn a_tool_result_says_what_it_carried_that_is_not_text() {
    let read = call_result(result(
        vec![
            types::ContentValue::Text("found it".to_owned()),
            types::ContentValue::ResourceLink(types::ResourceLink {
                uri: "file:///a.md".to_owned(),
                name: "a.md".to_owned(),
                title: None,
                description: None,
                mime_type: None,
                size: Some(3),
                icons_json: None,
            }),
            types::ContentValue::Embedded(types::EmbeddedResource {
                uri: "file:///b.md".to_owned(),
                media_type: None,
                annotations_json: None,
                metadata_json: None,
                data: types::ResourceData::Text("inside".to_owned()),
            }),
            types::ContentValue::Audio(types::BinaryContent {
                media_type: "audio/wav".to_owned(),
                data: vec![1, 2, 3],
            }),
        ],
        Some(r#"{"unused":true}"#),
    ));

    let lines: Vec<&str> = read.model_output.lines().collect();
    assert_eq!(lines[0], "found it");
    let parsed: Vec<serde_json::Value> = lines[1..]
        .iter()
        .map(|line| serde_json::from_str(line).expect("each block is JSON"))
        .collect();
    assert_eq!(parsed[0]["uri"], "file:///a.md");
    assert_eq!(parsed[0].get("title"), Some(&Value::Null));
    assert_eq!(parsed[0]["size"], 3);
    assert_eq!(parsed[1]["resource"]["text"], "inside");
    assert_eq!(parsed[2]["mimeType"], "audio/wav");
    assert_eq!(parsed[2]["delivery"], "audio content was not sent to the model");
    assert_eq!(parsed.len(), 3, "the structured copy is not repeated");
}

#[test]
fn a_binary_resource_describes_delivery_without_sending_its_bytes() {
    let resource = types::EmbeddedResource {
        uri: "file:///a.bin".to_owned(),
        media_type: Some("application/octet-stream".to_owned()),
        annotations_json: None,
        metadata_json: None,
        data: types::ResourceData::Blob(vec![1, 2, 3]),
    };
    let read = call_result(result(vec![types::ContentValue::Embedded(resource)], None));
    let parsed: Value = serde_json::from_str(&read.model_output).expect("resource block");
    assert_eq!(parsed["type"], "resource");
    let description = &parsed["resource"];
    assert_eq!(description["uri"], "file:///a.bin");
    assert_eq!(description["mimeType"], "application/octet-stream");
    assert_eq!(
        description["delivery"],
        "binary resource content was not sent to the model"
    );
    assert_eq!(description.as_object().expect("resource description").len(), 3);
}

#[test]
fn a_result_with_only_structured_data_still_answers_the_model() {
    let read = call_result(result(Vec::new(), Some(r#"{"count":2}"#)));
    assert_eq!(read.model_output, r#"{"count":2}"#);
}

#[test]
fn a_result_flagged_as_an_error_is_never_a_success() {
    let mut flagged = result(Vec::new(), None);
    flagged.is_error = true;
    assert_eq!(call_result(flagged).status, CallStatus::ToolFailure);
}
