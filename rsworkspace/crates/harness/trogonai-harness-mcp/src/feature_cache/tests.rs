use super::*;

fn test_key(scope: CacheScope, identity: Digest) -> CacheKey {
    build_cache_key(CacheKeyInput {
        server_identity: "server",
        protocol_version: "2026-07-28",
        capability: Capability::ToolsList,
        normalized_arguments: "{}",
        scope,
        auth_identity: identity,
    })
}

fn test_metadata(key: CacheKey, generation: u64, content: &str) -> SnapshotMetadata {
    SnapshotMetadata {
        key,
        connection_generation: 4,
        catalog_generation: generation,
        fetched_at_ms: 100,
        expires_at_ms: 200,
        scope: if key.private_auth_identity.is_none() {
            CacheScope::Public
        } else {
            CacheScope::Private
        },
        freshness: Freshness::Fresh,
        refresh_attempt: 0,
        retry_at_ms: 0,
        content_digest: digest(content.as_bytes()),
        subscription: None,
    }
}

fn modern_expectation(subscription: SubscriptionIdentity) -> SubscriptionExpectation {
    SubscriptionExpectation {
        protocol: Protocol::Modern,
        capability_advertised: true,
        connection_generation: 5,
        event_connection_generation: 5,
        subscription: Some(subscription),
        acknowledged: false,
    }
}

#[test]
fn duplicate_notifications_are_idempotent() {
    let expectation = SubscriptionExpectation {
        connection_generation: 4,
        event_connection_generation: 4,
        acknowledged: true,
        ..modern_expectation(SubscriptionIdentity {
            request_id: 17,
            generation: 3,
        })
    };
    let notification = Notification {
        kind: NotificationKind::ToolsListChanged,
        subscription_id: Some(17),
        ..Notification::default()
    };
    let classified = classify_notification(&expectation, &notification);
    assert_eq!(classified, NotificationDecision::Invalidate);
    assert_eq!(decide_coalesce(false, classified), CoalesceDecision::Enqueue);
    assert_eq!(decide_coalesce(true, classified), CoalesceDecision::AlreadyPending);
}

#[test]
fn failed_refresh_preserves_the_last_valid_snapshot() {
    let key = test_key(CacheScope::Private, auth_identity(&[]));
    let current = test_metadata(key, 9, "valid snapshot");
    let failed = failed_refresh(&current, 250);
    assert_eq!(failed.freshness, Freshness::FailedRefresh);
    assert_eq!(failed.catalog_generation, current.catalog_generation);
    assert_eq!(failed.content_digest, current.content_digest);
    assert!(failed.retry_at_ms > 250);
}

#[test]
fn a_stale_generation_cannot_replace_newer_state() {
    let key = test_key(CacheScope::Public, auth_identity(&[]));
    let current = test_metadata(key, 12, "newer");
    assert_eq!(
        authorize_replacement(&current, 4, 11, &key, &key, &digest(b"older")),
        ReplacementDecision::RejectStaleGeneration
    );
}

#[test]
fn private_cache_state_cannot_cross_authentication_identities() {
    let first_identity = auth_identity(&[Header {
        name: "Authorization",
        value: "first",
    }]);
    let second_identity = auth_identity(&[Header {
        name: "Authorization",
        value: "second",
    }]);
    let first = test_key(CacheScope::Private, first_identity);
    let second = test_key(CacheScope::Private, second_identity);
    let decision = decide_refresh(&test_metadata(first, 1, "private"), &second, 101, false);
    assert_eq!(decision.action, RefreshAction::Refresh);
    assert!(!decision.may_serve_snapshot);

    assert_eq!(
        test_key(CacheScope::Public, first_identity),
        test_key(CacheScope::Public, second_identity)
    );
    assert_eq!(
        authorize_replacement(
            &test_metadata(first, 1, "private"),
            4,
            1,
            &second,
            &first,
            &digest(b"replacement"),
        ),
        ReplacementDecision::RejectCacheKey
    );
}

#[test]
fn equivalent_validated_refreshes_do_not_replace_snapshot_content() {
    let key = test_key(CacheScope::Public, auth_identity(&[]));
    let current = test_metadata(key, 2, "same schema");
    assert_eq!(
        authorize_replacement(&current, 4, 2, &key, &key, &digest(b"same schema")),
        ReplacementDecision::MetadataOnly
    );
}

#[test]
fn valid_changed_refresh_authorizes_one_whole_snapshot_replacement() {
    let key = test_key(CacheScope::Public, auth_identity(&[]));
    let current = test_metadata(key, 2, "old complete snapshot");
    assert_eq!(
        authorize_replacement(&current, 4, 2, &key, &key, &digest(b"new complete snapshot")),
        ReplacementDecision::ReplaceSnapshot
    );
}

#[test]
fn expiry_and_retry_arithmetic_saturate() {
    assert_eq!(expiry_from_ttl(u64::MAX - 1, 10), u64::MAX);
    let key = test_key(CacheScope::Public, auth_identity(&[]));
    let metadata = SnapshotMetadata {
        refresh_attempt: RETRY_MAX_ATTEMPT,
        ..test_metadata(key, 1, "snapshot")
    };
    let failed = failed_refresh(&metadata, u64::MAX - 1);
    assert_eq!(failed.retry_at_ms, u64::MAX);
    assert_eq!(failed.refresh_attempt, RETRY_MAX_ATTEMPT);
    assert_eq!(retry_delay_ms(RETRY_MAX_ATTEMPT), RETRY_MAX_MS);
    assert_eq!(retry_delay_ms(u8::MAX), RETRY_MAX_MS);
    assert_eq!(retry_delay_ms(0), RETRY_INITIAL_MS);
    assert_eq!(retry_delay_ms(1), 200);
}

#[test]
fn ttl_defaults_are_version_scoped_and_preserve_clock_boundaries() {
    assert_eq!(snapshot_ttl(Protocol::Modern, Some(0)), 0);
    assert_eq!(snapshot_ttl(Protocol::Modern, None), 0);
    assert_eq!(snapshot_ttl(Protocol::Modern, Some(u64::MAX)), u64::MAX);
    assert_eq!(snapshot_ttl(Protocol::Legacy, None), u64::MAX);

    let key = test_key(CacheScope::Public, auth_identity(&[]));
    let metadata = SnapshotMetadata {
        expires_at_ms: 500,
        ..test_metadata(key, 1, "boundary")
    };
    assert_eq!(decide_refresh(&metadata, &key, 499, false).action, RefreshAction::Hit);
    assert_eq!(
        decide_refresh(&metadata, &key, 500, false).action,
        RefreshAction::Refresh
    );
}

#[test]
fn paginated_cache_expiry_uses_each_page_receive_time() {
    let first_expiry = page_expiry(Protocol::Modern, 1_000, Some(100));
    assert_eq!(first_expiry, 1_100);

    let later_expiry = page_expiry(Protocol::Modern, 1_050, Some(500));
    assert_eq!(earliest_expiry(Some(first_expiry), later_expiry), first_expiry);
    assert_eq!(earliest_expiry(None, later_expiry), later_expiry);
    assert_eq!(page_expiry(Protocol::Modern, u64::MAX - 1, Some(100)), u64::MAX);
    assert_eq!(page_expiry(Protocol::Modern, 2_000, Some(0)), 2_000);
    assert_eq!(page_expiry(Protocol::Modern, 3_000, None), 3_000);
    assert_eq!(page_expiry(Protocol::Legacy, 4_000, None), u64::MAX);
}

#[test]
fn modern_notification_classification_rejects_malformed_late_and_duplicate_events() {
    let base = modern_expectation(SubscriptionIdentity {
        request_id: 8,
        generation: 2,
    });
    let acknowledged = SubscriptionExpectation {
        acknowledged: true,
        ..base
    };
    let late = SubscriptionExpectation {
        event_connection_generation: 4,
        ..acknowledged
    };
    let notification = |kind, subscription_id, cancelled_request_id| Notification {
        kind,
        subscription_id,
        cancelled_request_id,
        resource_uri: None,
    };
    let cases = [
        (
            base,
            notification(NotificationKind::SubscriptionAcknowledged, None, None),
            NotificationDecision::IgnoreMalformed,
        ),
        (
            base,
            notification(NotificationKind::SubscriptionAcknowledged, Some(9), None),
            NotificationDecision::IgnoreLateGeneration,
        ),
        (
            base,
            notification(NotificationKind::SubscriptionAcknowledged, Some(8), None),
            NotificationDecision::Acknowledge,
        ),
        (
            acknowledged,
            notification(NotificationKind::SubscriptionAcknowledged, Some(8), None),
            NotificationDecision::IgnoreDuplicate,
        ),
        (
            late,
            notification(NotificationKind::ToolsListChanged, Some(8), None),
            NotificationDecision::IgnoreLateGeneration,
        ),
        (
            acknowledged,
            notification(NotificationKind::SubscriptionCancelled, None, Some(8)),
            NotificationDecision::CloseSubscription,
        ),
        (
            base,
            notification(NotificationKind::SubscriptionFilterUnsupported, Some(8), None),
            NotificationDecision::CloseUnsupported,
        ),
        (
            base,
            notification(NotificationKind::SubscriptionFilterUnsupported, None, None),
            NotificationDecision::IgnoreMalformed,
        ),
        (
            acknowledged,
            notification(NotificationKind::SubscriptionCancelled, None, Some(7)),
            NotificationDecision::IgnoreLateGeneration,
        ),
        (
            acknowledged,
            notification(NotificationKind::SubscriptionCancelled, None, None),
            NotificationDecision::IgnoreMalformed,
        ),
        (
            acknowledged,
            notification(NotificationKind::ToolsListChanged, Some(8), None),
            NotificationDecision::Invalidate,
        ),
        (
            base,
            notification(NotificationKind::ToolsListChanged, Some(8), None),
            NotificationDecision::IgnoreLateGeneration,
        ),
        (
            base,
            notification(NotificationKind::Other, Some(8), None),
            NotificationDecision::IgnoreUnrelated,
        ),
    ];
    for (expectation, notification, expected) in cases {
        assert_eq!(
            classify_notification(&expectation, &notification),
            expected,
            "{:?} {:?}",
            expectation.acknowledged,
            notification.kind
        );
    }
}

#[test]
fn a_legacy_server_invalidates_on_the_notification_alone() {
    let expectation = SubscriptionExpectation {
        protocol: Protocol::Legacy,
        subscription: None,
        ..modern_expectation(SubscriptionIdentity {
            request_id: 1,
            generation: 1,
        })
    };
    for kind in [
        NotificationKind::ToolsListChanged,
        NotificationKind::ResourcesListChanged,
        NotificationKind::ResourceUpdated,
        NotificationKind::PromptsListChanged,
    ] {
        assert_eq!(
            classify_notification(
                &expectation,
                &Notification {
                    kind,
                    ..Notification::default()
                }
            ),
            NotificationDecision::Invalidate
        );
    }
    assert_eq!(
        classify_notification(
            &expectation,
            &Notification {
                kind: NotificationKind::SubscriptionAcknowledged,
                ..Notification::default()
            }
        ),
        NotificationDecision::IgnoreUnrelated
    );
}

#[test]
fn a_capability_nobody_advertised_is_never_acted_on() {
    let expectation = SubscriptionExpectation {
        capability_advertised: false,
        ..modern_expectation(SubscriptionIdentity {
            request_id: 1,
            generation: 1,
        })
    };
    assert_eq!(
        classify_notification(
            &expectation,
            &Notification {
                kind: NotificationKind::ToolsListChanged,
                subscription_id: Some(1),
                ..Notification::default()
            }
        ),
        NotificationDecision::IgnoreUnadvertised
    );
}

#[test]
fn a_modern_connection_with_no_subscription_acts_on_nothing() {
    let expectation = SubscriptionExpectation {
        subscription: None,
        ..modern_expectation(SubscriptionIdentity {
            request_id: 1,
            generation: 1,
        })
    };
    assert_eq!(
        classify_notification(
            &expectation,
            &Notification {
                kind: NotificationKind::ToolsListChanged,
                subscription_id: Some(1),
                ..Notification::default()
            }
        ),
        NotificationDecision::IgnoreLateGeneration
    );
}

#[test]
fn a_requested_refresh_expires_immediately_without_disturbing_a_fetch() {
    let key = test_key(CacheScope::Public, auth_identity(&[]));
    let metadata = test_metadata(key, 1, "snapshot");
    let stale = request_refresh(&metadata);
    assert_eq!(stale.freshness, Freshness::Stale);
    assert_eq!(stale.expires_at_ms, 0);
    assert_eq!(stale.retry_at_ms, 0);
    assert_eq!(stale.content_digest, metadata.content_digest);

    let refreshing = begin_refresh(&metadata);
    let still_refreshing = request_refresh(&refreshing);
    assert_eq!(still_refreshing.freshness, Freshness::Refreshing);
}

#[test]
fn refresh_state_survives_a_reader_asking_at_the_wrong_moment() {
    let key = test_key(CacheScope::Public, auth_identity(&[]));
    let metadata = test_metadata(key, 1, "snapshot");

    let refreshing = begin_refresh(&metadata);
    assert_eq!(refreshing.freshness, Freshness::Refreshing);
    let decision = decide_refresh(&refreshing, &key, 999, true);
    assert_eq!(decision.action, RefreshAction::AlreadyRefreshing);
    assert!(decision.may_serve_snapshot);
    assert_eq!(effective_freshness(&refreshing, 999, true), Freshness::Refreshing);

    let failed = failed_refresh(&metadata, 1_000);
    let decision = decide_refresh(&failed, &key, 1_050, false);
    assert_eq!(decision.action, RefreshAction::RetryLater);
    assert!(decision.may_serve_snapshot);
    assert_eq!(
        decide_refresh(&failed, &key, failed.retry_at_ms, false).action,
        RefreshAction::Refresh
    );
    assert_eq!(effective_freshness(&failed, 150, false), Freshness::FailedRefresh);
}

#[test]
fn an_invalidated_entry_is_stale_before_its_clock_says_so() {
    let key = test_key(CacheScope::Public, auth_identity(&[]));
    let metadata = test_metadata(key, 1, "snapshot");
    assert_eq!(effective_freshness(&metadata, 150, false), Freshness::Fresh);
    assert_eq!(effective_freshness(&metadata, 150, true), Freshness::Stale);
    assert_eq!(effective_freshness(&metadata, 200, false), Freshness::Stale);

    let decision = decide_refresh(&metadata, &key, 150, true);
    assert_eq!(decision.action, RefreshAction::Refresh);
    assert!(decision.may_serve_snapshot);
}

#[test]
fn header_order_is_part_of_the_partition_identity() {
    let authorization = Header {
        name: "Authorization",
        value: "token",
    };
    let tenant = Header {
        name: "X-Tenant",
        value: "one",
    };
    assert_ne!(
        auth_identity(&[authorization, tenant]),
        auth_identity(&[tenant, authorization])
    );
    assert_eq!(
        auth_identity(&[authorization, tenant]),
        auth_identity(&[authorization, tenant])
    );
}

#[test]
fn length_prefixing_keeps_adjacent_headers_from_running_together() {
    let split = auth_identity(&[Header {
        name: "ab",
        value: "cd",
    }]);
    let joined = auth_identity(&[Header {
        name: "a",
        value: "bcd",
    }]);
    assert_ne!(split, joined);
}
