use super::{Congestion, Willingness, grant_covers, willingness_matches};

#[test]
fn willingness_requires_exact_role_and_enough_budget() {
    let ready = Willingness {
        role_id: Some("reviewer"),
        max_budget: Some(5),
    };
    assert!(willingness_matches(ready, "reviewer", 5));
    assert!(willingness_matches(ready, "reviewer", 1));
    assert!(!willingness_matches(ready, "reviewer", 6));
    assert!(!willingness_matches(ready, "author", 1));
    assert!(!willingness_matches(
        Willingness {
            role_id: None,
            max_budget: Some(5),
        },
        "reviewer",
        1
    ));
    assert!(!willingness_matches(
        Willingness {
            role_id: Some("reviewer"),
            max_budget: None,
        },
        "reviewer",
        1
    ));
}

#[test]
fn grant_requires_role_and_every_capability() {
    let roles = ["reviewer".into(), "author".into()];
    let caps = ["verify".into(), "ship".into()];
    assert!(grant_covers(&roles, &caps, "reviewer", &["verify".into()]));
    assert!(grant_covers(
        &roles,
        &caps,
        "reviewer",
        &["verify".into(), "ship".into()]
    ));
    assert!(!grant_covers(&roles, &caps, "ops", &["verify".into()]));
    assert!(!grant_covers(
        &roles,
        &caps,
        "reviewer",
        &["verify".into(), "missing".into()]
    ));
    assert!(grant_covers(&roles, &caps, "author", &[]));
}

#[test]
fn congestion_blocks_any_busy_signal() {
    assert!(
        !Congestion {
            unacknowledged_batch: false,
            pending_inbox: false,
            unsettled_delivery: false,
        }
        .blocks()
    );
    assert!(
        Congestion {
            unacknowledged_batch: true,
            pending_inbox: false,
            unsettled_delivery: false,
        }
        .blocks()
    );
    assert!(
        Congestion {
            unacknowledged_batch: false,
            pending_inbox: true,
            unsettled_delivery: false,
        }
        .blocks()
    );
    assert!(
        Congestion {
            unacknowledged_batch: false,
            pending_inbox: false,
            unsettled_delivery: true,
        }
        .blocks()
    );
}
