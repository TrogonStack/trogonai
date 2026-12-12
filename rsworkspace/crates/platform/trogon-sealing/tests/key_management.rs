#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::convert::Infallible;
use std::sync::Arc;

use trogon_key_management::{KeyPurpose, KeyRef, TenantId, test_support::InMemoryKeyManagement};
use trogon_sealing::{
    DataKeyRef, Generation, KeyManagementSealing, LeasedOpener, LeasedSealer, MessageFullName, ObjectName,
    ObjectStoreName, SealingContext, SealingKeySet, SealingKeySource, ShareWraps,
};
use zeroize::Zeroizing;

const TENANT: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567ABCDEFGHIJKLMNOPQRSTUVWX";

fn context() -> SealingContext {
    SealingContext::object(
        TENANT.parse().expect("tenant"),
        "OBJ_files".parse::<ObjectStoreName>().expect("store"),
        ObjectName::new("imports/abc/1/nonce").expect("object"),
        MessageFullName::new("trogonai.files.imports.v1alpha1.FileStored").expect("message"),
    )
}

fn key_set(keys: Vec<KeyRef>) -> SealingKeySet {
    SealingKeySet::new(context().series_id(), Generation::new(1).expect("generation"), keys).expect("key set")
}

#[derive(Clone)]
struct TestSource {
    current: SealingKeySet,
    stored: SealingKeySet,
}

impl SealingKeySource for TestSource {
    type Error = Infallible;

    async fn current_key(
        &self,
        series: &trogon_sealing::SeriesId,
        _units: trogon_sealing::SealingUnits,
    ) -> Result<SealingKeySet, Self::Error> {
        assert_eq!(series, self.current.series());
        Ok(self.current.clone())
    }

    async fn stored_key(&self, key_ref: &DataKeyRef, _wraps: &ShareWraps) -> Result<SealingKeySet, Self::Error> {
        assert_eq!(key_ref.series_id(), self.stored.series());
        assert_eq!(key_ref.generation(), self.stored.generation());
        Ok(self.stored.clone())
    }
}

fn kms() -> InMemoryKeyManagement {
    let kms = InMemoryKeyManagement::default();
    for (key, byte) in [("platform-key", 9), ("customer-key", 7)] {
        kms.install_key(
            KeyRef::new(key).expect("key ref"),
            TenantId::new(TENANT).expect("tenant"),
            KeyPurpose::new("sealing").expect("purpose"),
            Zeroizing::new([byte; 32]),
        )
        .expect("install key");
    }
    kms
}

fn adapter(kms: InMemoryKeyManagement) -> KeyManagementSealing<TestSource, InMemoryKeyManagement> {
    let platform = KeyRef::new("platform-key").expect("platform");
    let customer = KeyRef::new("customer-key").expect("customer");
    let current = key_set(vec![platform.clone(), customer.clone()]);
    let stored = key_set(vec![platform, customer]);
    KeyManagementSealing::new(TestSource { current, stored }, kms)
}

#[tokio::test]
async fn key_management_adapter_seals_and_opens_with_real_wrapping() {
    let sealer = LeasedSealer::new(Arc::new(adapter(kms())));
    let opener = LeasedOpener::new(Arc::new(adapter(kms())));
    let plaintext = b"customer-managed file bytes";

    let content = sealer.seal(&context(), plaintext).await.expect("seal");
    let opened = opener.open(&content, &context()).await.expect("open");

    assert_eq!(opened.as_slice(), plaintext);
    let envelope = trogon_sealing::SealedEnvelope::try_from(&content).expect("envelope");
    assert_eq!(envelope.wraps().as_slice().len(), 2);
    assert_eq!(envelope.wraps().as_slice()[0].kek_ref().as_str(), "platform-key");
    assert_eq!(envelope.wraps().as_slice()[1].kek_ref().as_str(), "customer-key");
}

#[tokio::test]
async fn key_management_adapter_refuses_a_stored_key_mismatch() {
    let sealer = LeasedSealer::new(Arc::new(adapter(kms())));
    let content = sealer.seal(&context(), b"secret").await.expect("seal");

    let wrong = key_set(vec![KeyRef::new("platform-key").expect("platform")]);
    let opener = LeasedOpener::new(Arc::new(KeyManagementSealing::new(
        TestSource {
            current: wrong.clone(),
            stored: wrong,
        },
        kms(),
    )));
    let error = opener
        .open(&content, &context())
        .await
        .expect_err("mismatched stored keys must fail");
    assert!(matches!(error, trogon_sealing::LeasedOpenError::Lease(_)), "{error:?}");
}

#[test]
fn key_sets_reject_empty_duplicate_and_oversized_wrapping_keys() {
    let key = KeyRef::new("platform-key").expect("key");
    assert!(SealingKeySet::new(context().series_id(), Generation::new(1).expect("generation"), vec![]).is_err());
    assert!(
        SealingKeySet::new(
            context().series_id(),
            Generation::new(1).expect("generation"),
            vec![key.clone(), key],
        )
        .is_err()
    );
    assert!(
        SealingKeySet::new(
            context().series_id(),
            Generation::new(1).expect("generation"),
            vec![
                KeyRef::new("one").expect("key"),
                KeyRef::new("two").expect("key"),
                KeyRef::new("three").expect("key"),
            ],
        )
        .is_err()
    );
}
