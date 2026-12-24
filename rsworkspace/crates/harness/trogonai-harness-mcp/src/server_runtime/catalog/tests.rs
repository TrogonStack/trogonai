use super::*;
use crate::features::common::ResourceContent;
use crate::features::prompts::{ContentKind, Message, Role};

#[test]
fn a_server_that_only_announces_changes_exposes_no_features() {
    let capabilities = ServerCapabilities {
        resources_list_changed: true,
        prompts_list_changed: true,
        resources_subscribe: true,
        ..ServerCapabilities::default()
    };
    assert!(!capabilities.exposes_features());
}

#[test]
fn a_server_that_publishes_anything_exposes_features() {
    for capabilities in [
        ServerCapabilities {
            resources: true,
            ..ServerCapabilities::default()
        },
        ServerCapabilities {
            prompts: true,
            ..ServerCapabilities::default()
        },
        ServerCapabilities {
            completion: true,
            ..ServerCapabilities::default()
        },
    ] {
        assert!(capabilities.exposes_features());
    }
}

#[test]
fn an_empty_tool_catalog_is_available_rather_than_absent() {
    let snapshot = ToolCatalogSnapshot::empty();
    assert!(snapshot.tools.is_empty());
    assert!(snapshot.available);
    assert!(snapshot.metadata.is_none());
}

#[test]
fn a_default_feature_catalog_is_unavailable_until_one_is_fetched() {
    assert!(!ResourceCatalogSnapshot::default().available);
    assert!(!ResourceTemplateCatalogSnapshot::default().available);
    assert!(!PromptCatalogSnapshot::default().available);
}

#[test]
fn each_catalog_kind_names_the_call_it_answers() {
    assert_eq!(FeatureCatalogKind::Resources.capability(), Capability::ResourcesList);
    assert_eq!(
        FeatureCatalogKind::ResourceTemplates.capability(),
        Capability::ResourceTemplatesList
    );
    assert_eq!(FeatureCatalogKind::Prompts.capability(), Capability::PromptsList);
}

#[test]
fn each_catalog_kind_names_the_notification_that_retires_it() {
    assert_eq!(
        FeatureCatalogKind::Resources.invalidation(),
        FeatureInvalidation::Resources
    );
    assert_eq!(
        FeatureCatalogKind::ResourceTemplates.invalidation(),
        FeatureInvalidation::ResourceTemplates
    );
    assert_eq!(FeatureCatalogKind::Prompts.invalidation(), FeatureInvalidation::Prompts);
}

#[test]
fn resource_images_keep_only_supported_well_formed_blobs() {
    let images = resource_images(&[ResourceContent {
        uri: "file:///a".to_owned(),
        mime_type: Some("image/png".to_owned()),
        annotations_json: None,
        metadata_json: None,
        data: ResourceData::Blob("not-base64".to_owned()),
    }]);
    assert!(images.is_empty());
}

#[test]
fn prompt_images_flatten_array_and_single_message_content() {
    let messages = vec![
        Message {
            role: Role::User,
            content_kind: ContentKind::Text,
            content_json: r#"[{"type":"image","data":"not-base64","mimeType":"image/png"}]"#.to_owned(),
        },
        Message {
            role: Role::User,
            content_kind: ContentKind::Text,
            content_json: r#"{"type":"image","data":"not-base64","mimeType":"image/png"}"#.to_owned(),
        },
    ];
    assert!(prompt_images(&messages).is_empty());
}

#[test]
fn a_prompt_identity_reads_the_prompt_list_cache() {
    assert_eq!(FeatureIdentityKind::Prompt.capability(), Capability::PromptsList);
    assert_eq!(FeatureIdentityKind::Resource.capability(), Capability::ResourcesList);
    assert_eq!(
        FeatureIdentityKind::ResourceTemplate.capability(),
        Capability::ResourceTemplatesList
    );
}
