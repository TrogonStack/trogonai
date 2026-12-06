use std::sync::atomic::AtomicBool;

use trogonai_harness_host::memory::FixedClock;

use super::*;
use crate::feature_cache::{CacheKey, CacheScope, Capability, Freshness, SnapshotMetadata};
use crate::features::common::CacheScope as FeatureCacheScope;

fn metadata(capability: Capability) -> SnapshotMetadata {
    SnapshotMetadata {
        key: CacheKey {
            server_identity: [2u8; 32],
            protocol_version: [3u8; 32],
            capability,
            normalized_arguments: [4u8; 32],
            private_auth_identity: None,
        },
        connection_generation: 1,
        catalog_generation: 9,
        fetched_at_ms: 10,
        expires_at_ms: 100,
        scope: CacheScope::Public,
        freshness: Freshness::Fresh,
        refresh_attempt: 0,
        retry_at_ms: 0,
        content_digest: [0u8; 32],
        subscription: None,
    }
}

fn server() -> CatalogIdentity<'static> {
    CatalogIdentity {
        server_name: "docs",
        connection_generation: 1,
        auth_generation: 0,
    }
}

fn descriptor(uri: &str) -> resources::Descriptor {
    resources::Descriptor {
        uri: uri.to_owned(),
        name: "entry".to_owned(),
        ..resources::Descriptor::default()
    }
}

fn template(uri_template: &str) -> resources::Template {
    resources::Template {
        uri_template: uri_template.to_owned(),
        name: "family".to_owned(),
        ..resources::Template::default()
    }
}

fn catalogs() -> FeatureCatalogs {
    let mut catalogs = FeatureCatalogs::default();
    catalogs.resources.catalog = Some(resources::ResourceCatalog {
        items: vec![descriptor("file:///notes.md")],
        fetched_at_ms: 1,
        expires_at_ms: 2,
        cache_scope: FeatureCacheScope::Public,
    });
    catalogs.resources.metadata = Some(metadata(Capability::ResourcesList));
    catalogs.resources.available = true;
    catalogs.resource_templates.catalog = Some(resources::TemplateCatalog {
        items: vec![template("file:///{name}.md")],
        fetched_at_ms: 1,
        expires_at_ms: 2,
        cache_scope: FeatureCacheScope::Public,
    });
    catalogs.resource_templates.metadata = Some(metadata(Capability::ResourceTemplatesList));
    catalogs.resource_templates.available = true;
    catalogs.prompts.catalog = Some(prompts::Catalog {
        prompts: vec![prompts::Prompt {
            name: "review".to_owned(),
            ..prompts::Prompt::default()
        }],
        fetched_at_ms: 1,
        expires_at_ms: 2,
        cache_scope: FeatureCacheScope::Public,
    });
    catalogs.prompts.metadata = Some(metadata(Capability::PromptsList));
    catalogs.prompts.available = true;
    catalogs
}

fn control() -> OperationControl<'static> {
    OperationControl::until(i64::MAX, None)
}

fn clock() -> FixedClock {
    FixedClock::new()
}

#[test]
fn a_listed_uri_pins_the_resource_itself() {
    let found = catalogs()
        .concrete_resource_identity(server(), "file:///notes.md")
        .expect("the catalog is readable")
        .expect("the uri is listed");
    assert_eq!(found.kind, FeatureIdentityKind::Resource);
    assert_eq!(found.identity, "file:///notes.md");
    assert_eq!(found.requested_uri, None);
    assert_eq!(found.catalog_generation, 9);
}

#[test]
fn an_unlisted_uri_is_not_an_error_on_its_own() {
    let found = catalogs()
        .concrete_resource_identity(server(), "file:///other.md")
        .expect("the catalog is readable");
    assert!(found.is_none());
}

#[test]
fn a_catalog_the_server_stopped_offering_cannot_be_read() {
    let mut catalogs = catalogs();
    catalogs.resources.available = false;
    assert_eq!(
        catalogs.concrete_resource_identity(server(), "file:///notes.md"),
        Err(FeatureIdentityError::ResourceCatalogUnavailable)
    );
}

#[test]
fn an_unlisted_uri_falls_through_to_the_templates() {
    let found = catalogs()
        .resource_identity_with_templates(server(), "file:///other.md", &control(), &clock())
        .expect("a template answers");
    assert_eq!(found.kind, FeatureIdentityKind::ResourceTemplate);
    assert_eq!(found.identity, "file:///{name}.md");
    assert_eq!(found.requested_uri.as_deref(), Some("file:///other.md"));
}

#[test]
fn a_listed_uri_never_reaches_the_templates() {
    let found = catalogs()
        .resource_identity_with_templates(server(), "file:///notes.md", &control(), &clock())
        .expect("the resource answers");
    assert_eq!(found.kind, FeatureIdentityKind::Resource);
}

#[test]
fn a_uri_no_template_answers_is_not_found() {
    assert_eq!(
        catalogs().resource_identity_with_templates(server(), "https://example.test/x", &control(), &clock()),
        Err(FeatureIdentityError::ResourceNotFound)
    );
}

#[test]
fn a_cancelled_walk_stops_before_it_decides() {
    let cancelled = AtomicBool::new(true);
    let control = OperationControl::until(i64::MAX, Some(&cancelled));
    let outcome = catalogs().resource_identity_with_templates(server(), "file:///other.md", &control, &clock());
    assert!(matches!(
        outcome,
        Err(FeatureIdentityError::Halted(OperationHaltedError::Cancelled(_)))
    ));
}

#[test]
fn a_named_prompt_is_pinned_and_an_unnamed_one_is_not() {
    let catalogs = catalogs();
    let found = catalogs
        .prompt_identity(server(), "review", None)
        .expect("the prompt is listed");
    assert_eq!(found.kind, FeatureIdentityKind::Prompt);
    assert_eq!(
        catalogs.prompt_identity(server(), "missing", None),
        Err(FeatureIdentityError::PromptNotFound)
    );
}

#[test]
fn arguments_that_do_not_satisfy_the_prompt_are_refused() {
    assert_eq!(
        catalogs().prompt_identity(server(), "review", Some("not json")),
        Err(FeatureIdentityError::PromptInvalidArguments)
    );
}

#[test]
fn a_template_is_pinned_by_its_exact_spelling() {
    let catalogs = catalogs();
    let found = catalogs
        .resource_template_identity(server(), "file:///{name}.md")
        .expect("the template is listed");
    assert_eq!(found.kind, FeatureIdentityKind::ResourceTemplate);
    assert_eq!(found.requested_uri, None);
    assert_eq!(
        catalogs.resource_template_identity(server(), "file:///{other}.md"),
        Err(FeatureIdentityError::ResourceTemplateNotFound)
    );
}

#[test]
fn a_snapshot_of_a_still_listed_entry_is_current() {
    let catalogs = catalogs();
    let pinned = catalogs
        .concrete_resource_identity(server(), "file:///notes.md")
        .expect("readable")
        .expect("listed");
    assert!(catalogs.snapshot_is_current(server(), &pinned));
}

#[test]
fn a_snapshot_from_another_connection_is_stale() {
    let catalogs = catalogs();
    let pinned = catalogs
        .concrete_resource_identity(server(), "file:///notes.md")
        .expect("readable")
        .expect("listed");
    let moved = CatalogIdentity {
        connection_generation: 2,
        ..server()
    };
    assert!(!catalogs.snapshot_is_current(moved, &pinned));
}

#[test]
fn a_snapshot_from_another_server_is_stale() {
    let catalogs = catalogs();
    let pinned = catalogs
        .concrete_resource_identity(server(), "file:///notes.md")
        .expect("readable")
        .expect("listed");
    let elsewhere = CatalogIdentity {
        server_name: "notes",
        ..server()
    };
    assert!(!catalogs.snapshot_is_current(elsewhere, &pinned));
}

#[test]
fn a_snapshot_of_an_entry_the_catalog_dropped_is_stale() {
    let mut catalogs = catalogs();
    let pinned = catalogs
        .concrete_resource_identity(server(), "file:///notes.md")
        .expect("readable")
        .expect("listed");
    catalogs
        .resources
        .catalog
        .as_mut()
        .expect("the catalog is there")
        .items
        .clear();
    assert!(!catalogs.snapshot_is_current(server(), &pinned));
}

#[test]
fn a_snapshot_from_an_older_catalog_generation_is_stale() {
    let mut catalogs = catalogs();
    let pinned = catalogs
        .concrete_resource_identity(server(), "file:///notes.md")
        .expect("readable")
        .expect("listed");
    catalogs
        .resources
        .metadata
        .as_mut()
        .expect("the metadata is there")
        .catalog_generation = 10;
    assert!(!catalogs.snapshot_is_current(server(), &pinned));
}

#[test]
fn a_template_snapshot_whose_uri_no_longer_resolves_is_stale() {
    let mut catalogs = catalogs();
    let pinned = catalogs
        .resource_identity_with_templates(server(), "file:///other.md", &control(), &clock())
        .expect("a template answers");
    assert!(catalogs.snapshot_is_current(server(), &pinned));

    let items = &mut catalogs
        .resource_templates
        .catalog
        .as_mut()
        .expect("the catalog is there")
        .items;
    items.clear();
    items.push(template("file:///{name}.txt"));
    assert!(!catalogs.snapshot_is_current(server(), &pinned));
}
