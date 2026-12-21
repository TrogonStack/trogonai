use super::*;

fn descriptor(uri: &str, name: &str) -> resources::Descriptor {
    resources::Descriptor {
        uri: uri.to_owned(),
        name: name.to_owned(),
        ..resources::Descriptor::default()
    }
}

#[test]
fn a_field_boundary_cannot_be_moved_without_changing_the_digest() {
    let one = digest_resources(&[descriptor("ab", "c")]);
    let other = digest_resources(&[descriptor("a", "bc")]);
    assert_ne!(one, other);
}

#[test]
fn an_absent_field_is_not_an_empty_one() {
    let absent = digest_resources(&[descriptor("u", "n")]);
    let empty = digest_resources(&[resources::Descriptor {
        uri: "u".to_owned(),
        name: "n".to_owned(),
        title: Some(String::new()),
        ..resources::Descriptor::default()
    }]);
    assert_ne!(absent, empty);
}

#[test]
fn a_size_the_server_did_not_state_is_not_a_size_of_zero() {
    let unstated = digest_resources(&[descriptor("u", "n")]);
    let zero = digest_resources(&[resources::Descriptor {
        uri: "u".to_owned(),
        name: "n".to_owned(),
        size: Some(0),
        ..resources::Descriptor::default()
    }]);
    assert_ne!(unstated, zero);
}

#[test]
fn the_same_listing_digests_the_same_twice() {
    let items = [descriptor("u", "n"), descriptor("v", "m")];
    assert_eq!(digest_resources(&items), digest_resources(&items));
}

#[test]
fn reordering_a_listing_changes_the_digest() {
    let forwards = [descriptor("u", "n"), descriptor("v", "m")];
    let backwards = [descriptor("v", "m"), descriptor("u", "n")];
    assert_ne!(digest_resources(&forwards), digest_resources(&backwards));
}

#[test]
fn a_required_argument_digests_differently_from_an_optional_one() {
    let prompt = |required: bool| prompts::Prompt {
        name: "p".to_owned(),
        arguments: vec![prompts::Argument {
            name: "a".to_owned(),
            description: None,
            required,
        }],
        ..prompts::Prompt::default()
    };
    assert_ne!(digest_prompts(&[prompt(true)]), digest_prompts(&[prompt(false)]));
}

#[test]
fn text_and_blob_contents_that_read_the_same_still_digest_differently() {
    let content = |data: ResourceData| ResourceContent {
        uri: "u".to_owned(),
        mime_type: None,
        annotations_json: None,
        metadata_json: None,
        data,
    };
    assert_ne!(
        digest_resource_contents(&[content(ResourceData::Text("x".to_owned()))]),
        digest_resource_contents(&[content(ResourceData::Blob("x".to_owned()))]),
    );
}

#[test]
fn a_template_summary_says_it_is_a_template() {
    let template = resources::Template {
        uri_template: "file:///{path}".to_owned(),
        name: "files".to_owned(),
        ..resources::Template::default()
    };
    let summary = ResourceSummary::from_template("server", &template);
    assert!(summary.is_template);
    assert_eq!(summary.uri, "file:///{path}");
    assert_eq!(summary.server_name, "server");
}

#[test]
fn a_resource_summary_says_it_is_not_a_template() {
    let summary = ResourceSummary::from_descriptor("server", &descriptor("file:///a", "a"));
    assert!(!summary.is_template);
    assert_eq!(summary.uri, "file:///a");
}

#[test]
fn a_prompt_summary_keeps_every_argument_it_declares() {
    let prompt = prompts::Prompt {
        name: "p".to_owned(),
        arguments: vec![
            prompts::Argument {
                name: "a".to_owned(),
                description: Some("first".to_owned()),
                required: true,
            },
            prompts::Argument {
                name: "b".to_owned(),
                description: None,
                required: false,
            },
        ],
        ..prompts::Prompt::default()
    };
    let summary = PromptSummary::from_prompt("server", &prompt);
    assert_eq!(summary.arguments, prompt.arguments);
    assert_eq!(summary.server_name, "server");
}

#[test]
fn two_sets_of_headers_that_authenticate_differently_land_in_different_partitions() {
    let one = auth_identity_for_headers(&[HttpHeader {
        name: "authorization".to_owned(),
        value: "Bearer one".to_owned(),
    }]);
    let other = auth_identity_for_headers(&[HttpHeader {
        name: "authorization".to_owned(),
        value: "Bearer other".to_owned(),
    }]);
    assert_ne!(one, other);
}

#[test]
fn an_empty_tool_catalog_still_has_a_digest() {
    assert_eq!(digest_mcp_tools(&[]), digest_mcp_tools(&[]));
}

#[test]
fn a_tool_tag_is_part_of_what_makes_a_catalog_current() {
    let tool = |tags: Vec<String>| McpTool {
        server_name: "s".to_owned(),
        original_name: "t".to_owned(),
        prefixed_name: "s__t".to_owned(),
        title: None,
        description: "d".to_owned(),
        input_schema_json: "{}".to_owned(),
        output_schema_json: None,
        icons_json: None,
        annotations_json: None,
        metadata_json: None,
        tags,
        search_text: String::new(),
        server_instructions: None,
    };
    assert_ne!(
        digest_mcp_tools(&[tool(vec!["one".to_owned()])]),
        digest_mcp_tools(&[tool(vec!["other".to_owned()])]),
    );
}

#[test]
fn a_template_listing_and_a_resource_listing_are_digested_by_their_own_fields() {
    let template = resources::Template {
        uri_template: "u".to_owned(),
        name: "n".to_owned(),
        ..resources::Template::default()
    };
    let one = digest_resource_templates(std::slice::from_ref(&template));
    let other = digest_resource_templates(&[resources::Template {
        uri_template: "v".to_owned(),
        ..template
    }]);
    assert_ne!(one, other);
}
