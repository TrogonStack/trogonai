#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::convert::Infallible;
use std::sync::Arc;

use trogon_key_management::{KeyPurpose, KeyRef, TenantId, test_support::InMemoryKeyManagement};
use trogon_sealing::{
    ConfirmedSealReservation, DataKeyRef, Generation, KeyManagementSealing, KeyManagementSealingError, LeaseForOpen,
    LeaseForSeal, LeasedOpener, LeasedSealer, MessageFullName, ObjectName, ObjectStoreName, SealingContext,
    SealingKeySet, SealingKeySource, SealingUnits, ShareWraps,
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

fn key_set(generation: u32, keys: Vec<KeyRef>) -> SealingKeySet {
    SealingKeySet::new(
        context().series_id(),
        Generation::new(generation).expect("generation"),
        keys,
    )
    .expect("key set")
}

fn units(n: u64) -> SealingUnits {
    SealingUnits::new(n).expect("units")
}

/// Test-only confirmed debit. Not [`Clone`], so issuance consumes it once.
#[derive(Debug)]
struct TestConfirmedSealReservation {
    key_ref: DataKeyRef,
    wraps: ShareWraps,
    units: SealingUnits,
}

impl TestConfirmedSealReservation {
    fn new(key_ref: DataKeyRef, wraps: ShareWraps, units: SealingUnits) -> Self {
        Self { key_ref, wraps, units }
    }
}

impl ConfirmedSealReservation for TestConfirmedSealReservation {
    fn key_ref(&self) -> &DataKeyRef {
        &self.key_ref
    }

    fn wraps(&self) -> &ShareWraps {
        &self.wraps
    }

    fn units(&self) -> SealingUnits {
        self.units
    }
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

fn platform_customer() -> (KeyRef, KeyRef) {
    (
        KeyRef::new("platform-key").expect("platform"),
        KeyRef::new("customer-key").expect("customer"),
    )
}

fn adapter(kms: InMemoryKeyManagement) -> KeyManagementSealing<TestSource, InMemoryKeyManagement> {
    let (platform, customer) = platform_customer();
    let current = key_set(1, vec![platform.clone(), customer.clone()]);
    let stored = key_set(1, vec![platform, customer]);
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

    let wrong = key_set(1, vec![KeyRef::new("platform-key").expect("platform")]);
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

#[tokio::test]
async fn confirmed_seal_rejects_zero_and_oversized_units() {
    let (platform, customer) = platform_customer();
    let selection = key_set(1, vec![platform, customer]);
    let authority = KeyManagementSealing::new(
        TestSource {
            current: selection.clone(),
            stored: selection.clone(),
        },
        kms(),
    );
    let wraps = authority.prepare_share_wraps(&selection).await.expect("prepare");

    let zero = authority
        .lease_for_confirmed_seal(TestConfirmedSealReservation::new(
            selection.key_ref(),
            wraps.clone(),
            SealingUnits::ZERO,
        ))
        .await
        .expect_err("zero units must fail");
    assert!(matches!(zero, KeyManagementSealingError::Units), "{zero:?}");

    let oversized = authority
        .lease_for_confirmed_seal(TestConfirmedSealReservation::new(
            selection.key_ref(),
            wraps,
            units(SealingUnits::SEAL_CAP.get() + 1),
        ))
        .await
        .expect_err("oversized units must fail");
    assert!(matches!(oversized, KeyManagementSealingError::Units), "{oversized:?}");
}

#[tokio::test]
async fn prepare_share_wraps_and_confirmed_seal_reuse_exact_wraps() {
    let kms = kms();
    let (platform, customer) = platform_customer();
    let selection = key_set(3, vec![platform.clone(), customer.clone()]);
    let authority = KeyManagementSealing::new(
        TestSource {
            current: selection.clone(),
            stored: selection.clone(),
        },
        kms,
    );

    let wraps = authority.prepare_share_wraps(&selection).await.expect("prepare");
    assert_eq!(wraps.as_slice().len(), 2);
    assert_eq!(wraps.as_slice()[0].kek_ref().as_str(), "platform-key");
    assert_eq!(wraps.as_slice()[1].kek_ref().as_str(), "customer-key");

    let lease = authority
        .lease_for_confirmed_seal(TestConfirmedSealReservation::new(
            selection.key_ref(),
            wraps.clone(),
            units(17),
        ))
        .await
        .expect("confirmed seal");

    assert_eq!(lease.key_ref(), &selection.key_ref());
    assert_eq!(&lease.wraps, &wraps);
    assert_eq!(lease.generation().get(), 3);

    let opened = authority
        .lease_for_open(lease.key_ref(), &lease.wraps)
        .await
        .expect("open reuse");
    assert_eq!(opened.key_ref(), lease.key_ref());
    assert_eq!(opened.data_key.expose_secret(), lease.data_key.expose_secret());
}

#[tokio::test]
async fn confirmed_seal_refuses_stale_generation_and_reordered_wraps() {
    let (platform, customer) = platform_customer();
    let current = key_set(2, vec![platform.clone(), customer.clone()]);
    let authority = KeyManagementSealing::new(
        TestSource {
            current: current.clone(),
            stored: current.clone(),
        },
        kms(),
    );
    let wraps = authority.prepare_share_wraps(&current).await.expect("prepare");

    let stale_err = authority
        .lease_for_confirmed_seal(TestConfirmedSealReservation::new(
            DataKeyRef::new(context().series_id(), Generation::new(1).expect("generation")),
            wraps.clone(),
            units(1),
        ))
        .await
        .expect_err("stale generation must fail");
    assert!(
        matches!(stale_err, KeyManagementSealingError::InvalidSelection),
        "{stale_err:?}"
    );

    let reordered = ShareWraps::new(vec![wraps.as_slice()[1].clone(), wraps.as_slice()[0].clone()]).expect("reordered");
    let reorder_err = authority
        .lease_for_confirmed_seal(TestConfirmedSealReservation::new(
            current.key_ref(),
            reordered,
            units(1),
        ))
        .await
        .expect_err("reordered wraps must fail");
    assert!(
        matches!(reorder_err, KeyManagementSealingError::InvalidSelection),
        "{reorder_err:?}"
    );
}

#[tokio::test]
async fn confirmed_seal_refuses_unauthorized_stored_key_set() {
    let (platform, customer) = platform_customer();
    let selection = key_set(1, vec![platform.clone(), customer.clone()]);
    let wraps = KeyManagementSealing::new(
        TestSource {
            current: selection.clone(),
            stored: selection.clone(),
        },
        kms(),
    )
    .prepare_share_wraps(&selection)
    .await
    .expect("prepare");

    let unauthorized = KeyManagementSealing::new(
        TestSource {
            current: selection.clone(),
            stored: key_set(1, vec![platform]),
        },
        kms(),
    );
    let error = unauthorized
        .lease_for_confirmed_seal(TestConfirmedSealReservation::new(selection.key_ref(), wraps, units(2)))
        .await
        .expect_err("unauthorized stored keys must fail");
    assert!(
        matches!(error, KeyManagementSealingError::InvalidSelection),
        "{error:?}"
    );
}

#[tokio::test]
async fn open_only_path_cannot_substitute_for_confirmed_seal_grant() {
    // lease_for_open accepts key_ref+wraps under stored_key alone and returns OpenLease
    // without a naming key. Seal reuse requires ConfirmedSealReservation; the open path
    // type system cannot produce a SealLease.
    let kms = kms();
    let (platform, customer) = platform_customer();
    let selection = key_set(1, vec![platform, customer]);
    let authority = KeyManagementSealing::new(
        TestSource {
            current: selection.clone(),
            stored: selection.clone(),
        },
        kms,
    );
    let wraps = authority.prepare_share_wraps(&selection).await.expect("prepare");
    let open = authority
        .lease_for_open(&selection.key_ref(), &wraps)
        .await
        .expect("open");
    let seal = authority
        .lease_for_confirmed_seal(TestConfirmedSealReservation::new(
            selection.key_ref(),
            wraps.clone(),
            units(1),
        ))
        .await
        .expect("seal");
    assert_eq!(open.key_ref(), seal.key_ref());
    assert_eq!(&open.wraps, &seal.wraps);
    assert_eq!(open.data_key.expose_secret(), seal.data_key.expose_secret());
    // naming_key exists only on the confirmed seal grant
    let _ = seal.naming_key.expose_secret();
}

#[tokio::test]
async fn confirmed_seal_does_not_call_current_key() {
    #[derive(Clone)]
    struct CountingSource {
        inner: TestSource,
        current_calls: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl SealingKeySource for CountingSource {
        type Error = Infallible;

        async fn current_key(
            &self,
            series: &trogon_sealing::SeriesId,
            units: trogon_sealing::SealingUnits,
        ) -> Result<SealingKeySet, Self::Error> {
            self.current_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.inner.current_key(series, units).await
        }

        async fn stored_key(&self, key_ref: &DataKeyRef, wraps: &ShareWraps) -> Result<SealingKeySet, Self::Error> {
            self.inner.stored_key(key_ref, wraps).await
        }
    }

    let (platform, customer) = platform_customer();
    let selection = key_set(1, vec![platform, customer]);
    let current_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let authority = KeyManagementSealing::new(
        CountingSource {
            inner: TestSource {
                current: selection.clone(),
                stored: selection.clone(),
            },
            current_calls: Arc::clone(&current_calls),
        },
        kms(),
    );
    let wraps = authority.prepare_share_wraps(&selection).await.expect("prepare");
    authority
        .lease_for_confirmed_seal(TestConfirmedSealReservation::new(selection.key_ref(), wraps, units(1)))
        .await
        .expect("confirmed seal");
    assert_eq!(
        current_calls.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "confirmed seal must not debit through current_key"
    );
}

#[tokio::test]
async fn lease_for_seal_still_mints_fresh_wraps_per_call() {
    let authority = adapter(kms());
    let first = authority
        .lease_for_seal(&context().series_id(), units(1))
        .await
        .expect("first");
    let second = authority
        .lease_for_seal(&context().series_id(), units(1))
        .await
        .expect("second");
    assert_ne!(first.wraps, second.wraps);
    assert_ne!(first.data_key.expose_secret(), second.data_key.expose_secret());
}
