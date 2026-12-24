use super::*;

fn key() -> AdminMutationKey {
    AdminMutationKey {
        owner: "tenant:tenant".to_owned(),
        principal: "operator".to_owned(),
        method: "PublishRelease".to_owned(),
        parent: "linear".to_owned(),
        request_id: "00000000-0000-4000-8000-000000000001".to_owned(),
    }
}

fn claim(phase: AdminMutationPhase) -> AdminMutationClaim {
    AdminMutationClaim {
        method: "PublishRelease".to_owned(),
        parent: "linear".to_owned(),
        target: AdminMutationTarget {
            kind: AdminMutationTargetKind::Release,
            parent: "linear".to_owned(),
            resource_id: "v1".to_owned(),
        },
        intent_digest: [7; 32],
        command_id: "00000000-0000-4000-8000-000000000001".to_owned(),
        phase,
        response: None,
    }
}

#[tokio::test]
async fn create_is_atomic_and_compare_and_swap_fences_completion() {
    let store = InMemoryAdminMutations::new();
    let key = key();
    let claimed = claim(AdminMutationPhase::Claimed);

    assert_eq!(
        store.create(&key, &claimed).await.expect("create"),
        AdminMutationCreate::Created(1)
    );
    assert_eq!(
        store.create(&key, &claimed).await.expect("duplicate"),
        AdminMutationCreate::AlreadyExists
    );

    let mut committed = claimed;
    committed.phase = AdminMutationPhase::Committed;
    committed.response = Some(vec![1, 2, 3]);
    assert!(!store.compare_and_swap(&key, 2, &committed).await.expect("stale CAS"));
    assert!(store.compare_and_swap(&key, 1, &committed).await.expect("current CAS"));

    let loaded = store.load(&key).await.expect("load").expect("record");
    assert_eq!(loaded.claim, committed);
    assert_eq!(loaded.revision, 2);
}
