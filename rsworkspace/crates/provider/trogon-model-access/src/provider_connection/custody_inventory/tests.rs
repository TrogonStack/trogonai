use nkeys::KeyPair;
use trogon_nats::test_support::JetStreamTestServer;

use super::*;

const PARENT: &str = "project-a";
const PROVIDER: &str = "openai";
const BASE_URL: &str = "https://api.openai.com/v1";

fn tenant() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap()
}

fn entry(tenant: &TenantAccount, index: usize) -> CustodyEntry {
    CustodyEntry {
        tenant: tenant.as_str().to_owned(),
        secret_ref: format!("{index:042}A"),
        parent_node_id: PARENT.to_owned(),
        provider_id: PROVIDER.to_owned(),
        base_url: BASE_URL.to_owned(),
        credential_owner: PARENT.to_owned(),
        credential_id: uuid::Uuid::new_v4().to_string(),
    }
}

async fn inventory(server: &JetStreamTestServer) -> ProviderCustodyInventory {
    let js = server.jetstream().await;
    js.create_stream(Config {
        name: CUSTODY_STREAM.to_owned(),
        subjects: vec![CUSTODY_SUBJECTS.to_owned()],
        allow_atomic_publish: true,
        deny_delete: true,
        deny_purge: true,
        ..Default::default()
    })
    .await
    .unwrap();
    ProviderCustodyInventory::open(&js).await.unwrap()
}

async fn append(inventory: &ProviderCustodyInventory, subject: String, payload: Vec<u8>) {
    inventory
        .context
        .publish(subject, payload.into())
        .await
        .unwrap()
        .await
        .unwrap();
}

#[test]
fn stored_api_key_authorization_supports_reviewed_static_key_schemes_only() {
    assert!(stored_api_key_authorization_supported(Some(
        v1alpha1::AuthorizationScheme::BearerToken,
    )));
    assert!(stored_api_key_authorization_supported(Some(
        v1alpha1::AuthorizationScheme::XApiKey,
    )));
    assert!(stored_api_key_authorization_supported(Some(
        v1alpha1::AuthorizationScheme::XGoogApiKey,
    )));
    for scheme in [
        v1alpha1::AuthorizationScheme::HecToken,
        v1alpha1::AuthorizationScheme::CloudflareAiGateway,
    ] {
        assert!(!stored_api_key_authorization_supported(Some(scheme)));
    }
    assert!(!stored_api_key_authorization_supported(None));
}

#[tokio::test]
async fn list_references_returns_sorted_exact_scope_and_ignores_other_tenant_history() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let inventory = inventory(&server).await;
    let owner = tenant();
    let other = tenant();
    let list = || inventory.list_references(&owner, PARENT, PROVIDER, BASE_URL);
    assert!(list().await.unwrap().is_empty());

    let first = entry(&owner, 1);
    let last = entry(&owner, 5);
    let expected = vec![first.secret_ref.clone(), last.secret_ref.clone()];
    inventory.publish(last).await.unwrap();
    inventory.publish(entry(&other, 0)).await.unwrap();
    inventory
        .publish(CustodyEntry {
            parent_node_id: "project-b".to_owned(),
            ..entry(&owner, 2)
        })
        .await
        .unwrap();
    inventory
        .publish(CustodyEntry {
            provider_id: "OpenAI".to_owned(),
            ..entry(&owner, 3)
        })
        .await
        .unwrap();
    inventory
        .publish(CustodyEntry {
            base_url: format!("{BASE_URL}/"),
            ..entry(&owner, 4)
        })
        .await
        .unwrap();
    inventory.publish(first).await.unwrap();
    append(&inventory, subject(&other, &expected[0]).unwrap(), Vec::new()).await;
    assert_eq!(list().await.unwrap(), expected);
    assert!(
        inventory
            .list_references(&other, PARENT, PROVIDER, BASE_URL)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn list_references_rejects_duplicates_forged_subjects_and_invalid_records_without_partial_results() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let inventory = inventory(&server).await;
    for case in 0..5 {
        let owner = tenant();
        let valid = entry(&owner, 1);
        let same_subject = subject(&owner, &valid.secret_ref).unwrap();
        inventory.publish(valid).await.unwrap();
        let row = entry(&owner, 2);
        let other_subject = subject(&owner, &row.secret_ref).unwrap();
        let (destination, payload) = match case {
            0 => (same_subject, serde_json::to_vec(&entry(&owner, 1)).unwrap()),
            1 => (other_subject, serde_json::to_vec(&entry(&tenant(), 2)).unwrap()),
            2 => (other_subject, serde_json::to_vec(&entry(&owner, 3)).unwrap()),
            3 => {
                let mut oversized = serde_json::to_vec(&row).unwrap();
                oversized.resize(MAX_CUSTODY_RECORD_BYTES + 1, b' ');
                (other_subject, oversized)
            }
            _ => (
                other_subject,
                serde_json::to_vec(&CustodyEntry {
                    credential_id: String::new(),
                    ..row
                })
                .unwrap(),
            ),
        };
        append(&inventory, destination, payload).await;
        assert!(
            inventory
                .list_references(&owner, PARENT, PROVIDER, BASE_URL)
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn list_references_bounds_all_tenant_rows_even_when_only_one_matches() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let inventory = inventory(&server).await;
    let owner = tenant();
    let first = entry(&owner, 0);
    let expected = first.secret_ref.clone();
    inventory.publish(first).await.unwrap();
    for index in 1..MAX_TENANT_ENTRIES {
        let row = CustodyEntry {
            parent_node_id: "project-b".to_owned(),
            ..entry(&owner, index)
        };
        append(
            &inventory,
            subject(&owner, &row.secret_ref).unwrap(),
            serde_json::to_vec(&row).unwrap(),
        )
        .await;
    }
    let list = || inventory.list_references(&owner, PARENT, PROVIDER, BASE_URL);
    assert_eq!(list().await.unwrap(), [expected]);
    inventory
        .publish(CustodyEntry {
            parent_node_id: "project-b".to_owned(),
            ..entry(&owner, MAX_TENANT_ENTRIES)
        })
        .await
        .unwrap();
    assert!(matches!(list().await, Err(CustodyInventoryError::Unavailable)));
}
