use super::*;
use crate::feature_cache::Capability;
use crate::features::common::{CacheHints, CacheScope as FeatureCacheScope, ResourceContent, ResourceData};

fn key(capability: Capability, private: bool) -> CacheKey {
    CacheKey {
        server_identity: [2u8; 32],
        protocol_version: [3u8; 32],
        capability,
        normalized_arguments: [4u8; 32],
        private_auth_identity: private.then_some([5u8; 32]),
    }
}

fn metadata(key: CacheKey, scope: CacheScope, expires_at_ms: u64) -> SnapshotMetadata {
    SnapshotMetadata {
        key,
        connection_generation: 1,
        catalog_generation: 1,
        fetched_at_ms: 0,
        expires_at_ms,
        scope,
        freshness: Freshness::Fresh,
        refresh_attempt: 0,
        retry_at_ms: 0,
        content_digest: [0u8; 32],
        subscription: None,
    }
}

fn read_result(text: &str) -> resources::ReadResult {
    resources::ReadResult {
        contents: vec![ResourceContent {
            uri: "file:///notes.md".to_owned(),
            mime_type: None,
            annotations_json: None,
            metadata_json: None,
            data: ResourceData::Text(text.to_owned()),
        }],
        cache: CacheHints {
            ttl_ms: None,
            scope: FeatureCacheScope::Public,
        },
        cache_eligible: true,
    }
}

fn entry(uri: &str, scope: CacheScope, expires_at_ms: u64) -> ResourceReadCacheEntry {
    ResourceReadCacheEntry {
        uri: uri.to_owned(),
        result: read_result("body"),
        metadata: metadata(
            key(Capability::ResourceRead, scope == CacheScope::Private),
            scope,
            expires_at_ms,
        ),
        auth_generation: 7,
    }
}

fn lookup(allow_stale: bool, now_ms: u64) -> ResourceReadLookup<'static> {
    ResourceReadLookup {
        server_name: "docs",
        uri: "file:///notes.md",
        public_key: key(Capability::ResourceRead, false),
        auth_generation: 7,
        now_ms,
        allow_stale,
    }
}

fn cache(entries: Vec<ResourceReadCacheEntry>) -> ResourceReadCache {
    let mut cache = ResourceReadCache::new();
    for entry in entries {
        cache.entries.push(entry);
    }
    cache
}

#[test]
fn an_empty_cache_misses_without_asking_for_a_private_key() {
    assert_eq!(
        ResourceReadCache::new().probe_public(lookup(false, 0)),
        PublicProbe::Miss
    );
}

#[test]
fn a_fresh_public_entry_answers() {
    let cache = cache(vec![entry("file:///notes.md", CacheScope::Public, 100)]);
    let PublicProbe::Hit(hit) = cache.probe_public(lookup(false, 10)) else {
        panic!("the fresh public entry should have answered");
    };
    assert_eq!(hit.server_name, "docs");
    assert_eq!(hit.uri, "file:///notes.md");
    assert_eq!(hit.contents.len(), 1);
    assert!(hit.untrusted);
}

#[test]
fn a_stale_public_entry_is_skipped_unless_it_was_asked_for() {
    let cache = cache(vec![entry("file:///notes.md", CacheScope::Public, 5)]);
    assert_eq!(cache.probe_public(lookup(false, 10)), PublicProbe::Miss);
    assert!(matches!(cache.probe_public(lookup(true, 10)), PublicProbe::Hit(_)));
}

#[test]
fn a_fresh_entry_is_skipped_when_the_stale_one_was_asked_for() {
    let cache = cache(vec![entry("file:///notes.md", CacheScope::Public, 100)]);
    assert_eq!(cache.probe_public(lookup(true, 10)), PublicProbe::Miss);
}

#[test]
fn a_private_entry_is_reported_rather_than_served_by_the_public_probe() {
    let cache = cache(vec![entry("file:///notes.md", CacheScope::Private, 100)]);
    assert_eq!(cache.probe_public(lookup(false, 10)), PublicProbe::PrivateCandidate);
}

#[test]
fn a_private_entry_answers_once_the_key_is_known() {
    let cache = cache(vec![entry("file:///notes.md", CacheScope::Private, 100)]);
    let private = key(Capability::ResourceRead, true);
    assert!(cache.lookup_private(lookup(false, 10), &private).is_some());
    assert!(
        cache
            .lookup_private(lookup(false, 10), &key(Capability::PromptsList, true))
            .is_none()
    );
}

#[test]
fn a_private_entry_from_a_replaced_identity_is_not_served() {
    let cache = cache(vec![entry("file:///notes.md", CacheScope::Private, 100)]);
    let moved = ResourceReadLookup {
        auth_generation: 8,
        ..lookup(false, 10)
    };
    assert!(
        cache
            .lookup_private(moved, &key(Capability::ResourceRead, true))
            .is_none()
    );
}

#[test]
fn the_private_key_is_never_worked_out_for_a_plain_miss() {
    let cache = ResourceReadCache::new();
    let outcome: Result<_, ()> = cache.cached_read(lookup(false, 0), || {
        panic!("nothing private is cached, so nothing should ask for the key")
    });
    assert_eq!(outcome, Ok(None));
}

#[test]
fn the_private_key_is_worked_out_only_when_something_private_is_there() {
    let cache = cache(vec![entry("file:///notes.md", CacheScope::Private, 100)]);
    let outcome: Result<_, ()> = cache.cached_read(lookup(false, 10), || Ok(key(Capability::ResourceRead, true)));
    assert!(outcome.expect("the key was worked out").is_some());
}

#[test]
fn a_failure_to_work_out_the_private_key_is_handed_back() {
    let cache = cache(vec![entry("file:///notes.md", CacheScope::Private, 100)]);
    let outcome = cache.cached_read(lookup(false, 10), || Err("no credentials"));
    assert_eq!(outcome, Err("no credentials"));
}

fn published<'read>(uri: &'read str, result: &'read resources::ReadResult) -> PublishedResourceRead<'read> {
    PublishedResourceRead {
        uri,
        result,
        key: key(Capability::ResourceRead, false),
        connection_generation: 1,
        received_at_ms: 0,
        expires_at_ms: 100,
        scope: CacheScope::Public,
        content_digest: [0u8; 32],
        auth_generation: 7,
    }
}

#[test]
fn publishing_the_same_uri_replaces_it_and_bumps_the_generation() {
    let mut cache = ResourceReadCache::new();
    let result = read_result("first");
    cache
        .publish(published("file:///notes.md", &result))
        .expect("the first publish counts");
    let second = read_result("second");
    cache
        .publish(published("file:///notes.md", &second))
        .expect("the second publish counts");

    assert_eq!(cache.len(), 1);
    assert_eq!(cache.entries()[0].metadata.catalog_generation, 2);
    assert_eq!(cache.entries()[0].result, second);
}

#[test]
fn a_full_cache_evicts_the_oldest_read() {
    let mut cache = ResourceReadCache::new();
    let result = read_result("body");
    for index in 0..=MAX_RESOURCE_READ_CACHE_ENTRIES {
        let uri = format!("file:///{index}.md");
        cache.publish(published(&uri, &result)).expect("every publish counts");
    }
    assert_eq!(cache.len(), MAX_RESOURCE_READ_CACHE_ENTRIES);
    assert_eq!(cache.entries()[0].uri, "file:///1.md");
}

#[test]
fn a_generation_that_cannot_be_counted_any_further_is_refused() {
    let mut cache = cache(vec![entry("file:///notes.md", CacheScope::Public, 100)]);
    cache.entries[0].metadata.catalog_generation = u64::MAX;
    let result = read_result("next");
    assert_eq!(
        cache.publish(published("file:///notes.md", &result)),
        Err(GenerationExhaustedError)
    );
}

#[test]
fn a_uri_is_only_collected_once() {
    let mut uris = Vec::new();
    append_unique_uri(&mut uris, "file:///a.md");
    append_unique_uri(&mut uris, "file:///a.md");
    append_unique_uri(&mut uris, "file:///b.md");
    assert_eq!(uris, vec!["file:///a.md", "file:///b.md"]);
}

#[test]
fn a_subscription_handoff_expires_every_snapshot_and_empties_the_reads() {
    let live = metadata(key(Capability::ToolsList, false), CacheScope::Public, 500);
    let mut tools = ToolCatalogSnapshot {
        metadata: Some(live),
        ..ToolCatalogSnapshot::empty()
    };
    let mut catalogs = FeatureCatalogs::default();
    catalogs.resources.metadata = Some(live);
    catalogs.prompts.metadata = Some(live);
    let mut reads = cache(vec![entry("file:///notes.md", CacheScope::Public, 100)]);

    expire_snapshots_for_subscription_handoff(&mut tools, &mut catalogs, &mut reads);

    assert_eq!(tools.metadata.expect("the tool metadata is there").expires_at_ms, 0);
    assert_eq!(
        catalogs
            .resources
            .metadata
            .expect("the resource metadata is there")
            .expires_at_ms,
        0
    );
    assert_eq!(
        catalogs
            .prompts
            .metadata
            .expect("the prompt metadata is there")
            .expires_at_ms,
        0
    );
    assert!(catalogs.resource_templates.metadata.is_none());
    assert!(reads.is_empty());
}
