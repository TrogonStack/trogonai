use super::*;
use crate::features::prompts::{Argument, ContentKind, Message, Role};
use crate::server_runtime::catalog::{PromptSummary, ResourceSummary};

fn resource(uri: &str) -> ResourceSummary {
    ResourceSummary {
        server_name: "docs".to_owned(),
        uri: uri.to_owned(),
        name: "Readme".to_owned(),
        title: None,
        description: None,
        mime_type: None,
        is_template: false,
    }
}

fn prompt(name: &str) -> PromptSummary {
    PromptSummary {
        server_name: "docs".to_owned(),
        name: name.to_owned(),
        title: None,
        description: None,
        arguments: Vec::new(),
    }
}

fn read(contents: Vec<ResourceContent>) -> ResourceReadResult {
    ResourceReadResult {
        server_name: "docs".to_owned(),
        uri: "file:///readme".to_owned(),
        contents,
        untrusted: true,
        protocol_diagnostic: None,
    }
}

fn content(data: ResourceData) -> ResourceContent {
    ResourceContent {
        uri: "file:///readme".to_owned(),
        mime_type: None,
        annotations_json: None,
        metadata_json: None,
        data,
    }
}

fn completion(values: Vec<String>) -> CompletionResult {
    CompletionResult {
        server_name: "docs".to_owned(),
        values,
        total: None,
        has_more: None,
        protocol_diagnostic: None,
    }
}

#[test]
fn every_rendering_opens_by_saying_whose_words_these_are() {
    let rendered = envelope_start(FeatureAction::PromptList, "docs");
    assert_eq!(
        rendered,
        r#"{"trust":"untrusted_external","authority":"none","action":"prompt_list","server":"docs""#
    );
}

#[test]
fn a_server_name_that_could_close_the_envelope_early_cannot() {
    let rendered = envelope_start(FeatureAction::PromptList, "do\"cs");
    assert!(rendered.ends_with(r#""server":"do\"cs""#));
}

#[test]
fn an_empty_catalog_is_still_an_answer() {
    let rendered = render_resource_catalog(
        FeatureAction::ResourceList,
        "docs",
        &ResourceCatalogResult { items: Vec::new() },
    );
    assert!(rendered.ends_with(r#","items":[]}"#));
    assert!(rendered.contains(r#""action":"resource_list""#));
}

#[test]
fn a_catalog_says_of_each_resource_only_what_the_server_said() {
    let rendered = render_resource_catalog(
        FeatureAction::ResourceList,
        "docs",
        &ResourceCatalogResult {
            items: vec![resource("file:///readme")],
        },
    );
    assert!(rendered.contains(r#"{"server":"docs","identity":"file:///readme","name":"Readme","template":false}"#));
}

#[test]
fn a_resource_the_server_described_is_described() {
    let mut item = resource("file:///readme");
    item.title = Some("The readme".to_owned());
    item.description = Some("What this is".to_owned());
    item.mime_type = Some("text/plain".to_owned());
    item.is_template = true;
    let rendered = render_resource_catalog(
        FeatureAction::ResourceTemplates,
        "docs",
        &ResourceCatalogResult { items: vec![item] },
    );
    assert!(
        rendered
            .contains(r#""title":"The readme","description":"What this is","mimeType":"text/plain","template":true"#)
    );
}

#[test]
fn resources_are_rendered_in_the_order_the_server_gave_them() {
    let rendered = render_resource_catalog(
        FeatureAction::ResourceList,
        "docs",
        &ResourceCatalogResult {
            items: vec![resource("file:///first"), resource("file:///second")],
        },
    );
    let first = rendered.find("file:///first").expect("the first is rendered");
    let second = rendered.find("file:///second").expect("the second is rendered");
    assert!(first < second);
}

#[test]
fn text_contents_are_handed_over_as_text() {
    let rendered = render_resource_read(&read(vec![content(ResourceData::Text("hello".to_owned()))]));
    assert!(rendered.contains(r#"{"uri":"file:///readme","type":"text","text":"hello"}"#));
}

#[test]
fn binary_contents_are_projected_as_delivery_notes() {
    let rendered = render_resource_read(&read(vec![content(ResourceData::Blob("aGk=".to_owned()))]));
    assert!(!rendered.contains(r#""blob":"aGk=""#));
    assert!(rendered.contains(r#""delivery":"binary resource content was not sent to the model""#));
}

#[test]
fn what_the_server_said_about_its_contents_is_carried_through_as_it_stands() {
    let mut only = content(ResourceData::Text("hello".to_owned()));
    only.mime_type = Some("text/plain".to_owned());
    only.annotations_json = Some(r#"{"audience":["user"]}"#.to_owned());
    only.metadata_json = Some(r#"{"seen":1}"#.to_owned());
    let rendered = render_resource_read(&read(vec![only]));
    assert!(rendered.contains(r#""mimeType":"text/plain","annotations":{"audience":["user"]},"_meta":{"seen":1}"#));
}

#[test]
fn a_read_names_what_was_read_and_who_it_was_read_from() {
    let rendered = render_resource_read(&read(Vec::new()));
    assert!(rendered.starts_with(
            r#"{"trust":"untrusted_external","authority":"none","action":"resource_read","server":"docs","identity":"file:///readme","contents":[]}"#
        ));
}

#[test]
fn a_prompt_catalog_names_each_prompt_by_the_name_that_fetches_it() {
    let rendered = render_prompt_catalog(
        "docs",
        &PromptCatalogResult {
            items: vec![prompt("review")],
        },
    );
    assert!(rendered.contains(r#"{"server":"docs","identity":"review","arguments":[]}"#));
}

#[test]
fn a_prompt_argument_says_whether_it_has_to_be_given() {
    let mut item = prompt("review");
    item.arguments = vec![
        Argument {
            name: "path".to_owned(),
            description: Some("What to review".to_owned()),
            required: true,
        },
        Argument {
            name: "depth".to_owned(),
            description: None,
            required: false,
        },
    ];
    let rendered = render_prompt_catalog("docs", &PromptCatalogResult { items: vec![item] });
    assert!(rendered.contains(
            r#""arguments":[{"name":"path","required":true,"description":"What to review"},{"name":"depth","required":false}]"#
        ));
}

#[test]
fn a_rendered_prompt_carries_its_messages_as_the_server_wrote_them() {
    let rendered = render_prompt_get(&PromptGetResult {
        server_name: "docs".to_owned(),
        name: "review".to_owned(),
        description: Some("Reviews a file".to_owned()),
        messages: vec![
            Message {
                role: Role::User,
                content_kind: ContentKind::Text,
                content_json: r#"{"type":"text","text":"hi"}"#.to_owned(),
            },
            Message {
                role: Role::Assistant,
                content_kind: ContentKind::Resource,
                content_json: r#"{"type":"resource"}"#.to_owned(),
            },
        ],
        untrusted: true,
        protocol_diagnostic: None,
    });
    assert!(rendered.contains(r#""identity":"review","description":"Reviews a file""#));
    assert!(rendered.contains(r#"{"role":"user","contentKind":"text","content":{"type":"text","text":"hi"}}"#));
    assert!(rendered.contains(r#"{"role":"assistant","contentKind":"resource","content":{"type":"resource"}}"#));
}

#[test]
fn a_prompt_that_says_nothing_about_itself_is_rendered_without_saying_it() {
    let rendered = render_prompt_get(&PromptGetResult {
        server_name: "docs".to_owned(),
        name: "review".to_owned(),
        description: None,
        messages: Vec::new(),
        untrusted: true,
        protocol_diagnostic: None,
    });
    assert!(!rendered.contains("description"));
    assert!(rendered.ends_with(r#","messages":[]}"#));
}

#[test]
fn a_completion_names_what_was_being_completed() {
    let mut request = FeatureRequest::new(FeatureAction::PromptComplete, "docs");
    request.identity = "review";
    request.argument_name = "path";
    let rendered = render_completion(
        FeatureAction::PromptComplete,
        &request,
        &completion(vec!["src".to_owned(), "docs".to_owned()]),
    );
    assert!(rendered.ends_with(r#""identity":"review","argument":"path","values":["src","docs"]}"#));
}

#[test]
fn a_server_that_counted_its_completions_is_quoted_on_the_count() {
    let request = FeatureRequest::new(FeatureAction::ResourceComplete, "docs");
    let mut result = completion(vec!["src".to_owned()]);
    result.total = Some(12);
    result.has_more = Some(true);
    let rendered = render_completion(FeatureAction::ResourceComplete, &request, &result);
    assert!(rendered.ends_with(r#""values":["src"],"total":12,"hasMore":true}"#));
}

#[test]
fn a_server_that_said_there_are_no_more_is_quoted_on_that_too() {
    let request = FeatureRequest::new(FeatureAction::ResourceComplete, "docs");
    let mut result = completion(Vec::new());
    result.has_more = Some(false);
    let rendered = render_completion(FeatureAction::ResourceComplete, &request, &result);
    assert!(rendered.ends_with(r#""values":[],"hasMore":false}"#));
}

#[test]
fn a_server_that_counted_nothing_is_not_quoted_on_a_count() {
    let request = FeatureRequest::new(FeatureAction::ResourceComplete, "docs");
    let rendered = render_completion(FeatureAction::ResourceComplete, &request, &completion(Vec::new()));
    assert!(!rendered.contains("total"));
    assert!(!rendered.contains("hasMore"));
}
