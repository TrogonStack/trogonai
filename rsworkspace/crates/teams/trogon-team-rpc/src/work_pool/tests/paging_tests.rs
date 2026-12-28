use super::*;

fn pages(first: Vec<EligibleWork>, next: &str, rest: Vec<EligibleWork>) -> ScriptedPool {
    ScriptedPool {
        pages: Mutex::new(
            [ListEligibleWorkResponse {
                offers: first,
                next_after_task_id: Some(next.into()),
            }]
            .into(),
        ),
        ..ScriptedPool::with_offers(rest)
    }
}

#[tokio::test]
async fn private_worker_checks_later_pages_for_the_inbox_head() {
    let pool = pages(
        vec![offer("a", 1, "builder", 1)],
        "a",
        vec![private_offer("b", 1, "builder", 1)],
    );
    pool.push_private_claim(Ok(private_claimed("b", 2, 1)));
    assert!(matches!(run_private(&pool, "builder", 1).await, Ok(Some(_))));
    assert_eq!(pool.claim_task_ids(), vec![Some("b".into())]);
    assert_eq!(pool.private_claim_count(), 1);
    assert_eq!(pool.work_claim_count(), 0);
    assert_eq!(pool.list_count(), 2);
}

#[tokio::test]
async fn every_page_requests_the_same_role_budget_and_claim_mode() {
    for private in [false, true] {
        let pool = pages(vec![offer("a", 1, "other", 1)], "a", vec![]);
        let result = if private {
            run_private(&pool, "builder", 7).await
        } else {
            run(&pool, "builder", 7).await
        };
        assert_eq!(result, Ok(None));
        let calls = pool
            .list_calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(calls.len(), 2);
        for (request, cursor) in calls.iter().zip([None, Some("a")]) {
            assert_eq!(request.after_task_id.as_deref(), cursor);
            assert_eq!(request.worker_match.role_id.as_deref(), Some("builder"));
            assert_eq!(request.worker_match.maximum_budget, Some(7));
            assert_eq!(request.worker_match.private_ready, Some(private));
        }
    }
}

#[tokio::test]
async fn corrupt_or_repeated_cursor_stops_before_claiming() {
    for pool in [
        pages(vec![], "a", vec![]),
        pages(vec![offer("a", 1, "builder", 1)], "b", vec![]),
        pages(vec![offer("a", 1, "other", 1)], "a", vec![offer("a", 1, "builder", 1)]),
        pages(vec![offer("b", 1, "other", 1)], "b", vec![offer("a", 1, "builder", 1)]),
    ] {
        assert_eq!(run(&pool, "builder", 1).await, Err(ClaimNextError::DiscoveryCorrupt));
        assert_eq!(pool.claim_count(), 0);
    }
}

#[tokio::test]
async fn conflict_limit_spans_pages_and_stops_discovery() {
    let pool = pages(
        (0..4).map(|i| offer(&format!("a{i}"), 1, "builder", 1)).collect(),
        "a3",
        (0..5).map(|i| offer(&format!("b{i}"), 1, "builder", 1)).collect(),
    );
    for _ in 0..MAX_CLAIM_ATTEMPTS {
        pool.push_claim(Err(PoolFault::Conflict));
    }
    assert_eq!(run(&pool, "builder", 1).await, Ok(None));
    assert_eq!(pool.list_count(), 2);
    assert_eq!(pool.claim_count(), MAX_CLAIM_ATTEMPTS);
}

#[tokio::test]
async fn shifting_pages_cannot_extend_a_scan_or_report_no_work() {
    let pool = ScriptedPool {
        pages: Mutex::new(
            (0..super::super::WORK_PAGE_LIMIT)
                .map(|i| {
                    let id = format!("a{i:03}");
                    ListEligibleWorkResponse {
                        offers: vec![offer(&id, 1, "other", 1)],
                        next_after_task_id: Some(id),
                    }
                })
                .collect(),
        ),
        ..Default::default()
    };
    assert_eq!(run(&pool, "builder", 1).await, Err(ClaimNextError::DiscoveryFailed));
    assert_eq!(pool.list_count(), super::super::WORK_PAGE_LIMIT);
    assert_eq!(pool.claim_count(), 0);
}

#[tokio::test]
async fn lost_attachment_stops_before_the_next_page() {
    let pool = pages(
        vec![offer("a", 1, "builder", 1)],
        "a",
        vec![private_offer("b", 1, "builder", 1)],
    );
    let attachment = attachment();
    let mut heartbeats = 0;
    let result = claim_next_for_role_with(
        &pool,
        project(),
        team(),
        "builder",
        1,
        OfferKind::PrivateReady {
            attachment: &attachment,
        },
        async || {
            heartbeats += 1;
            if heartbeats > 1 {
                return Err(ClaimNextError::DiscoveryFailed);
            }
            Ok(())
        },
    )
    .await;
    assert_eq!(result, Err(ClaimNextError::DiscoveryFailed));
    assert_eq!(heartbeats, 2);
    assert_eq!(pool.list_count(), 1);
    assert_eq!(pool.claim_count(), 0);
}
