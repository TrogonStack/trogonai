//! Concurrent callers against one vault.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use support::*;
use trogon_agent_vault_service::error::ServiceError;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_concurrent_adds_of_one_variable_name_yield_one_live_item() {
    for round in 0..10 {
        let h = Harness::new();
        let alice = person("alice");
        let vault = h.open(&alice).await;
        let mut tasks = Vec::new();
        for n in 0..2 {
            let service = h.service.clone();
            let alice = alice.clone();
            let vault = vault.clone();
            tasks.push(tokio::spawn(async move {
                service
                    .add_environment_secret(&alice, env(&vault, "API_TOKEN", &format!("value-{round}-{n}")))
                    .await
            }));
        }
        let mut ok = 0;
        for task in tasks {
            match task.await.unwrap() {
                Ok(_) => ok += 1,
                Err(error) => assert!(error.is_refusal("VARIABLE_NAME_TAKEN"), "round {round}: {error:?}"),
            }
        }
        assert_eq!(ok, 1, "round {round}");
        let counts = h.counts(&alice, &vault).await;
        assert_eq!((counts.all, counts.environment_secrets), (1, 1), "round {round}");
        assert_eq!(h.ports.secrets.live_secret_count(), 1, "round {round}");
        assert_eq!(h.ports.profiles.len(), 0);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_add_racing_a_close_never_leaves_an_item_in_a_closed_vault() {
    for round in 0..20 {
        let h = Harness::new();
        let alice = person("alice");
        let vault = h.open(&alice).await;
        let adder = {
            let service = h.service.clone();
            let (alice, vault) = (alice.clone(), vault.clone());
            tokio::spawn(async move { service.add_login(&alice, login(&vault, "example.com", "pw")).await })
        };
        let closer = {
            let service = h.service.clone();
            let (alice, vault) = (alice.clone(), vault.clone());
            tokio::spawn(async move { service.close_vault(&alice, &vault).await })
        };
        let added = adder.await.unwrap();
        let closed = closer.await.unwrap();
        match (&added, &closed) {
            (Ok(_), Err(error)) => assert!(error.is_refusal("VAULT_HAS_ITEMS"), "round {round}: {error:?}"),
            (Err(error), Ok(())) => {
                assert!(error.is_refusal("VAULT_NOT_OPEN"), "round {round}: {error:?}");
                assert_eq!(h.ports.secrets.live_secret_count(), 0, "round {round}");
                assert!(h.ports.profiles.is_empty(), "round {round}");
            }
            other => panic!(
                "round {round}: both succeeded or both failed: {:?}",
                other.0.as_ref().err().map(ServiceError::to_string)
            ),
        }
    }
}
