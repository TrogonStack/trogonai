use super::*;
use crate::feature_cache::{CacheKey, Capability, Freshness};

fn metadata(scope: CacheScope) -> SnapshotMetadata {
    SnapshotMetadata {
        key: CacheKey {
            server_identity: [2u8; 32],
            protocol_version: [3u8; 32],
            capability: Capability::ResourcesList,
            normalized_arguments: [4u8; 32],
            private_auth_identity: None,
        },
        connection_generation: 1,
        catalog_generation: 1,
        fetched_at_ms: 10,
        expires_at_ms: 100,
        scope,
        freshness: Freshness::Fresh,
        refresh_attempt: 0,
        retry_at_ms: 0,
        content_digest: [0u8; 32],
        subscription: None,
    }
}

fn resource_catalog(scope: FeatureCacheScope) -> resources::ResourceCatalog {
    resources::ResourceCatalog {
        items: Vec::new(),
        fetched_at_ms: 7,
        expires_at_ms: 70,
        cache_scope: scope,
    }
}

fn failure(kind: FeatureCatalogKind, source: Option<SnapshotMetadata>) -> RefreshFailure<'static> {
    RefreshFailure {
        kind,
        source,
        may_serve_snapshot: true,
        error: "McpTimeout",
    }
}

fn holding(metadata: SnapshotMetadata) -> FeatureCatalogs {
    FeatureCatalogs {
        resources: ResourceCatalogSnapshot {
            catalog: Some(resource_catalog(FeatureCacheScope::Public)),
            metadata: Some(metadata),
            auth_generation: 4,
            available: true,
        },
        ..FeatureCatalogs::default()
    }
}

#[test]
fn a_published_catalog_hands_back_what_it_displaced() {
    let mut catalogs = holding(metadata(CacheScope::Public));
    let retired = catalogs.publish(
        FetchedFeatureCatalog::Resources(FetchedResources {
            catalog: resource_catalog(FeatureCacheScope::Private),
            auth_identity: None,
        }),
        metadata(CacheScope::Private),
        9,
    );
    let RetiredFeatureCatalog::Resources(displaced) = retired else {
        panic!("a resource catalog displaces a resource catalog");
    };
    assert_eq!(displaced.auth_generation, 4);
    assert_eq!(catalogs.resources.auth_generation, 9);
    assert_eq!(
        catalogs.resources.catalog.as_ref().map(|catalog| catalog.cache_scope),
        Some(FeatureCacheScope::Private)
    );
}

#[test]
fn publishing_a_catalog_says_the_server_offers_that_feature() {
    let mut catalogs = FeatureCatalogs::default();
    drop(catalogs.publish(
        FetchedFeatureCatalog::Prompts(FetchedPrompts {
            catalog: prompts::Catalog {
                prompts: Vec::new(),
                fetched_at_ms: 7,
                expires_at_ms: 70,
                cache_scope: FeatureCacheScope::Public,
            },
            auth_identity: None,
        }),
        metadata(CacheScope::Public),
        1,
    ));
    assert!(catalogs.prompts.available);
    assert!(!catalogs.resources.available);
}

#[test]
fn publishing_one_catalog_leaves_the_other_two_alone() {
    let mut catalogs = holding(metadata(CacheScope::Public));
    drop(catalogs.publish(
        FetchedFeatureCatalog::ResourceTemplates(FetchedResourceTemplates {
            catalog: resources::TemplateCatalog {
                items: Vec::new(),
                fetched_at_ms: 7,
                expires_at_ms: 70,
                cache_scope: FeatureCacheScope::Public,
            },
            auth_identity: None,
        }),
        metadata(CacheScope::Public),
        1,
    ));
    assert_eq!(catalogs.resources.auth_generation, 4);
    assert!(catalogs.resource_templates.available);
}

#[test]
fn a_refresh_that_failed_ages_the_catalog_it_was_a_refresh_of() {
    let mut catalogs = holding(metadata(CacheScope::Public));
    let recorded = catalogs.record_refresh_failure(
        &failure(FeatureCatalogKind::Resources, Some(metadata(CacheScope::Public))),
        500,
        "docs",
        &Tracer::disabled(),
    );
    assert!(recorded);
    let aged = catalogs.resources.metadata.expect("the catalog is still held");
    assert_eq!(aged.freshness, Freshness::FailedRefresh);
    assert_eq!(aged.refresh_attempt, 1);
}

#[test]
fn a_refresh_of_nothing_ages_nothing() {
    let mut catalogs = holding(metadata(CacheScope::Public));
    let recorded = catalogs.record_refresh_failure(
        &failure(FeatureCatalogKind::Resources, None),
        500,
        "docs",
        &Tracer::disabled(),
    );
    assert!(!recorded);
    assert_eq!(
        catalogs.resources.metadata.map(|held| held.freshness),
        Some(Freshness::Fresh)
    );
}

#[test]
fn a_failure_against_a_catalog_that_has_since_been_replaced_ages_nothing() {
    let mut held = metadata(CacheScope::Public);
    held.catalog_generation = 7;
    let mut catalogs = holding(held);
    let recorded = catalogs.record_refresh_failure(
        &failure(FeatureCatalogKind::Resources, Some(metadata(CacheScope::Public))),
        500,
        "docs",
        &Tracer::disabled(),
    );
    assert!(!recorded);
    assert_eq!(
        catalogs.resources.metadata.map(|value| value.freshness),
        Some(Freshness::Fresh)
    );
}

#[test]
fn a_failure_about_a_different_question_ages_nothing() {
    let mut held = metadata(CacheScope::Public);
    held.key.normalized_arguments = [9u8; 32];
    let mut catalogs = holding(held);
    assert!(!catalogs.record_refresh_failure(
        &failure(FeatureCatalogKind::Resources, Some(metadata(CacheScope::Public))),
        500,
        "docs",
        &Tracer::disabled(),
    ));
}

#[test]
fn a_failure_that_cannot_keep_serving_takes_the_catalog_out_of_reach() {
    let mut catalogs = holding(metadata(CacheScope::Public));
    let mut refused = failure(FeatureCatalogKind::Resources, Some(metadata(CacheScope::Public)));
    refused.may_serve_snapshot = false;
    assert!(catalogs.record_refresh_failure(&refused, 500, "docs", &Tracer::disabled()));
    assert!(!catalogs.resources.available);
}

#[test]
fn a_failure_against_a_catalog_nothing_was_ever_learned_about_ages_nothing() {
    let mut catalogs = FeatureCatalogs::default();
    assert!(!catalogs.record_refresh_failure(
        &failure(FeatureCatalogKind::Prompts, Some(metadata(CacheScope::Public))),
        500,
        "docs",
        &Tracer::disabled(),
    ));
}

#[test]
fn a_public_catalog_stays_available_when_the_identity_moves() {
    let availability = FeatureCatalogAvailability {
        available: true,
        metadata: Some(metadata(CacheScope::Public)),
        auth_generation: 1,
    };
    assert!(availability.is_available_at(9));
}

#[test]
fn a_private_catalog_stops_being_available_when_the_identity_moves() {
    let availability = FeatureCatalogAvailability {
        available: true,
        metadata: Some(metadata(CacheScope::Private)),
        auth_generation: 1,
    };
    assert!(availability.is_available_at(1));
    assert!(!availability.is_available_at(2));
}

#[test]
fn a_catalog_with_no_metadata_is_never_available() {
    let availability = FeatureCatalogAvailability {
        available: true,
        metadata: None,
        auth_generation: 1,
    };
    assert!(!availability.is_available_at(1));
}

#[test]
fn a_server_that_stopped_offering_the_feature_is_never_available() {
    let availability = FeatureCatalogAvailability {
        available: false,
        metadata: Some(metadata(CacheScope::Public)),
        auth_generation: 1,
    };
    assert!(!availability.is_available_at(1));
}

#[test]
fn only_a_private_catalog_witnesses_an_identity() {
    let public = FeatureCatalogAvailability {
        available: true,
        metadata: Some(metadata(CacheScope::Public)),
        auth_generation: 3,
    };
    let private = FeatureCatalogAvailability {
        available: true,
        metadata: Some(metadata(CacheScope::Private)),
        auth_generation: 3,
    };
    assert_eq!(public.auth_witness(), None);
    assert_eq!(private.auth_witness(), Some(3));
}

#[test]
fn a_witness_that_no_longer_agrees_is_rejected() {
    assert_eq!(validate_auth_witness(None, 4), Ok(()));
    assert_eq!(validate_auth_witness(Some(4), 4), Ok(()));
    assert_eq!(validate_auth_witness(Some(3), 4), Err(FeatureCatalogChangedError));
}

#[test]
fn each_kind_reads_its_own_field() {
    let mut catalogs = FeatureCatalogs::default();
    catalogs.set_available(FeatureCatalogKind::Prompts, true);
    catalogs.prompts.metadata = Some(metadata(CacheScope::Public));

    assert!(catalogs.is_available(FeatureCatalogKind::Prompts, 0));
    assert!(!catalogs.is_available(FeatureCatalogKind::Resources, 0));
    assert!(!catalogs.is_available(FeatureCatalogKind::ResourceTemplates, 0));
}

#[test]
fn state_reports_the_metadata_alongside_the_verdict() {
    let mut catalogs = FeatureCatalogs::default();
    catalogs.set_available(FeatureCatalogKind::Resources, true);
    catalogs.resources.metadata = Some(metadata(CacheScope::Private));
    catalogs.resources.auth_generation = 5;

    let state = catalogs.state(FeatureCatalogKind::Resources, 5);
    assert!(state.available);
    assert!(state.metadata.is_some());

    let moved = catalogs.state(FeatureCatalogKind::Resources, 6);
    assert!(!moved.available);
    assert!(moved.metadata.is_some());
}

#[test]
fn a_fetched_catalog_reports_the_scope_the_pages_agreed_on() {
    let fetched = FetchedFeatureCatalog::Resources(FetchedResources {
        catalog: resource_catalog(FeatureCacheScope::Private),
        auth_identity: Some([1u8; 32]),
    });
    assert_eq!(fetched.kind(), FeatureCatalogKind::Resources);
    assert_eq!(fetched.scope(), CacheScope::Private);
    assert_eq!(fetched.auth_identity(), Some([1u8; 32]));
    assert_eq!(fetched.fetched_at_ms(), 7);
    assert_eq!(fetched.expires_at_ms(), 70);
}

#[test]
fn each_fetched_kind_digests_its_own_items() {
    let mut catalog = resource_catalog(FeatureCacheScope::Public);
    catalog.items.push(resources::Descriptor {
        uri: "file:///notes.md".to_owned(),
        name: "notes".to_owned(),
        ..resources::Descriptor::default()
    });
    let with_item = FetchedFeatureCatalog::Resources(FetchedResources {
        catalog,
        auth_identity: None,
    })
    .digest();
    let without_item = FetchedFeatureCatalog::Resources(FetchedResources {
        catalog: resource_catalog(FeatureCacheScope::Public),
        auth_identity: None,
    })
    .digest();
    assert_ne!(with_item, without_item);

    let templates = FetchedFeatureCatalog::ResourceTemplates(FetchedResourceTemplates {
        catalog: resources::TemplateCatalog {
            items: vec![resources::Template {
                uri_template: "file:///{name}.md".to_owned(),
                name: "notes".to_owned(),
                ..resources::Template::default()
            }],
            fetched_at_ms: 7,
            expires_at_ms: 70,
            cache_scope: FeatureCacheScope::Public,
        },
        auth_identity: None,
    })
    .digest();
    assert_ne!(with_item, templates);
}
