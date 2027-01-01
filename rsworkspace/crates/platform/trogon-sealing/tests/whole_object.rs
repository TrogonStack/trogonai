#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use buffa::Message as _;
use trogon_sealing::{
    AadLayout, DataKey, DataKeyRef, EventType, Generation, KekRef, KvKey, LeaseForOpen, LeaseForSeal, LeasedOpenError,
    LeasedOpener, LeasedSealError, LeasedSealer, MessageFullName, NamingKey, NatsMessageId, ObjectName,
    ObjectStoreName, OpenError, OpenLease, Opener, SealError, SealLease, SealedEnvelope, Sealer, SealingAlgorithm,
    SealingContext, SealingUnits, SeriesId, Share, ShareWrap, ShareWraps, StoredSubject, StreamName, WrappedDek,
    WrappingAlgorithm, derive_data_key, derive_keys,
};
use trogonai_key_custody_proto::sealing::v1::SealedContent;

const TENANT: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567ABCDEFGHIJKLMNOPQRSTUVWX";
const OTHER_TENANT: &str = "AZYXWVUTSRQPONMLKJIHGFEDCBA765432ZYXWVUTSRQPONMLKJIHGFED";
const OBJECT_AAD: &str = "0000001874726f676f6e2f7365616c696e672f6f626a6563742f7631000000384142434445464748494a4b4c4d4e4f505152535455565758595a3233343536374142434445464748494a4b4c4d4e4f5051525354555657580000000d4f424a5f6172746966616374730000000a61727469666163742d310000001974726f676f6e61692e73657373696f6e2e4172746966616374";

fn tenant() -> trogon_sealing::TenantId {
    TENANT.parse().expect("tenant")
}

fn other_tenant() -> trogon_sealing::TenantId {
    OTHER_TENANT.parse().expect("other tenant")
}

fn context() -> SealingContext {
    SealingContext::object(
        tenant(),
        "OBJ_artifacts".parse::<ObjectStoreName>().expect("store"),
        ObjectName::new("artifact-1").expect("object"),
        MessageFullName::new("trogonai.session.Artifact").expect("message"),
    )
}

fn files_context() -> SealingContext {
    SealingContext::object(
        tenant(),
        "OBJ_files".parse::<ObjectStoreName>().expect("store"),
        ObjectName::new("imports/abc/1/nonce").expect("object"),
        MessageFullName::new("trogonai.files.imports.v1alpha1.FileStored").expect("message"),
    )
}

fn shares() -> Vec<Share> {
    vec![Share::new([0x11; 32]), Share::new([0x22; 32])]
}

fn generation() -> Generation {
    Generation::new(3).expect("generation")
}

fn series() -> SeriesId {
    format!("{TENANT}.KV_creds").parse().expect("series")
}

fn keys(series: &SeriesId) -> (DataKey, NamingKey) {
    derive_keys(&shares(), SealingAlgorithm::Aes256GcmHkdfSha256, series, generation()).expect("keys")
}

fn wraps() -> ShareWraps {
    ShareWraps::new(vec![
        ShareWrap::new(
            KekRef::new("platform-kek").expect("kek"),
            WrappingAlgorithm::EnvelopeWrappingV1,
            WrappedDek::new(vec![1, 2, 3]).expect("wrapped"),
        ),
        ShareWrap::new(
            KekRef::new("customer-kek").expect("kek"),
            WrappingAlgorithm::EnvelopeWrappingV1,
            WrappedDek::new(vec![4, 5, 6]).expect("wrapped"),
        ),
    ])
    .expect("wraps")
}

#[test]
fn object_aad_matches_the_adr_vector() {
    assert_eq!(hex::encode(context().aad().expect("aad")), OBJECT_AAD);
    assert_eq!(context().layout(), AadLayout::Object);
    assert_eq!(context().series_id().to_string(), format!("{TENANT}.OBJ_artifacts"));
}

fn assert_layout_round_trips(context: &SealingContext, wire_layout: i32, aad_fields: &[&str]) {
    let mut expected_aad = Vec::new();
    for field in aad_fields {
        let len = u32::try_from(field.len()).expect("field length");
        expected_aad.extend_from_slice(&len.to_be_bytes());
        expected_aad.extend_from_slice(field.as_bytes());
    }
    assert_eq!(context.aad().expect("associated data"), expected_aad);

    let data_key = keys(&context.series_id()).0;
    let plaintext = b"stored record";
    let content = Sealer::new(data_key.clone(), wraps())
        .seal(context, plaintext)
        .expect("seal");
    let content = SealedContent::decode_from_slice(&content.encode_to_vec()).expect("decode");
    let descriptor = content.aad_descriptor.as_option().expect("AAD descriptor");
    assert_eq!(descriptor.layout.to_i32(), wire_layout);

    let opened = Opener::new(data_key).open(&content, context).expect("open");
    assert_eq!(opened.as_slice(), plaintext);
}

#[test]
fn published_layout_stream_event_round_trips() {
    let subject = format!("{TENANT}.files.stored");
    let context = SealingContext::stream_event(
        tenant(),
        StreamName::new("FILES").expect("stream"),
        StoredSubject::new(subject.clone()).expect("subject"),
        NatsMessageId::new("msg-1").expect("message id"),
        EventType::new("FileStored").expect("event type"),
    );
    assert_layout_round_trips(
        &context,
        1,
        &[
            "trogon/sealing/stream-event/v1",
            TENANT,
            "FILES",
            &subject,
            "msg-1",
            "FileStored",
        ],
    );
}

#[test]
fn published_layout_kv_record_round_trips() {
    let context = SealingContext::kv_record(
        tenant(),
        "KV_creds".parse().expect("store"),
        KvKey::new("credential-1").expect("key"),
        MessageFullName::new("example.CredentialRecord").expect("message"),
    );
    assert_layout_round_trips(
        &context,
        2,
        &[
            "trogon/sealing/kv-record/v1",
            TENANT,
            "KV_creds",
            "credential-1",
            "example.CredentialRecord",
        ],
    );
}

#[test]
fn published_layout_claim_blob_round_trips() {
    let context = SealingContext::claim_blob(
        tenant(),
        "OBJ_artifacts".parse().expect("store"),
        ObjectName::new("claims/artifact-1").expect("object"),
    );
    assert_layout_round_trips(
        &context,
        3,
        &[
            "trogon/sealing/claim-blob/v1",
            TENANT,
            "OBJ_artifacts",
            "claims/artifact-1",
        ],
    );
}

#[test]
fn object_series_uses_the_files_bucket() {
    assert_eq!(files_context().series_id().to_string(), format!("{TENANT}.OBJ_files"));
}

#[test]
fn generation_key_matches_the_existing_session_vector() {
    let data_key = derive_data_key(
        &shares(),
        SealingAlgorithm::Aes256GcmHkdfSha256,
        &series(),
        generation(),
    )
    .expect("data key");
    assert_eq!(
        hex::encode(data_key.expose_secret()),
        "74d65f461f36f391bd9102e818a24f01b74542c6a11f9cce1f1727783bcd7ece"
    );
    assert_eq!(data_key.key_ref(), &DataKeyRef::new(series(), generation()));
    let (data_key, naming_key) = keys(&series());
    assert_ne!(data_key.expose_secret(), naming_key.expose_secret());
}

#[test]
fn sealer_uses_the_generated_envelope() {
    let content = Sealer::new(keys(&context().series_id()).0, wraps())
        .seal(&context(), b"sealed file bytes")
        .expect("seal");
    let envelope = SealedEnvelope::try_from(&content).expect("generated envelope");
    assert_eq!(envelope.algorithm(), SealingAlgorithm::Aes256GcmHkdfSha256);
    assert_eq!(envelope.layout(), AadLayout::Object);
    assert_eq!(envelope.series_id(), &context().series_id());
    assert_eq!(envelope.generation(), generation());
    assert_eq!(envelope.wraps(), &wraps());
    assert_eq!(envelope.ciphertext().as_bytes().len(), b"sealed file bytes".len() + 16);

    let encoded = content.encode_to_vec();
    let decoded = SealedContent::decode_from_slice(&encoded).expect("decode");
    assert_eq!(SealedEnvelope::try_from(&decoded).expect("decoded envelope"), envelope);
}

#[test]
fn object_round_trips_through_the_sealer_and_opener() {
    let data_key = keys(&context().series_id()).0;
    let content = Sealer::new(data_key.clone(), wraps())
        .seal(&context(), b"")
        .expect("seal");
    let opened = Opener::new(data_key).open(&content, &context()).expect("open");
    assert_eq!(opened.as_slice(), b"");
}

#[test]
fn opening_binds_the_object_message_and_series() {
    let data_key = keys(&context().series_id()).0;
    let content = Sealer::new(data_key.clone(), wraps())
        .seal(&context(), b"secret")
        .expect("seal");
    let opener = Opener::new(data_key);

    for changed in [
        SealingContext::object(
            tenant(),
            "OBJ_artifacts".parse().expect("store"),
            ObjectName::new("artifact-2").expect("object"),
            MessageFullName::new("trogonai.session.Artifact").expect("message"),
        ),
        SealingContext::object(
            tenant(),
            "OBJ_artifacts".parse().expect("store"),
            ObjectName::new("artifact-1").expect("object"),
            MessageFullName::new("trogonai.session.Other").expect("message"),
        ),
    ] {
        assert!(matches!(
            opener.open(&content, &changed),
            Err(OpenError::IntegrityFailure)
        ));
    }

    let other = SealingContext::object(
        other_tenant(),
        "OBJ_artifacts".parse().expect("store"),
        ObjectName::new("artifact-1").expect("object"),
        MessageFullName::new("trogonai.session.Artifact").expect("message"),
    );
    assert!(matches!(
        opener.open(&content, &other),
        Err(OpenError::SeriesMismatch { .. })
    ));
}

#[test]
fn opening_refuses_tampered_ciphertext() {
    let data_key = keys(&context().series_id()).0;
    let mut content = Sealer::new(data_key.clone(), wraps())
        .seal(&context(), b"secret")
        .expect("seal");
    content.ciphertext[0] ^= 1;
    assert!(matches!(
        Opener::new(data_key).open(&content, &context()),
        Err(OpenError::IntegrityFailure)
    ));
}

#[test]
fn raw_seal_refuses_a_wrong_series_key() {
    let context = files_context();
    let result = Sealer::new(keys(&series()).0, wraps()).seal(&context, b"file bytes");

    assert!(matches!(
        result,
        Err(SealError::KeySeriesMismatch { expected, found })
            if expected == context.series_id() && found == series()
    ));
}

#[test]
fn raw_open_refuses_a_wrong_series_key() {
    let context = files_context();
    let content = Sealer::new(keys(&context.series_id()).0, wraps())
        .seal(&context, b"file bytes")
        .expect("seal");

    let result = Opener::new(keys(&series()).0).open(&content, &context);

    assert!(matches!(
        result,
        Err(OpenError::KeySeriesMismatch { expected, found })
            if expected == context.series_id() && found == series()
    ));
}

#[derive(Clone)]
struct FakeAuthority {
    series: SeriesId,
    generation: Generation,
    seals: Arc<AtomicUsize>,
    opens: Arc<AtomicUsize>,
}

impl FakeAuthority {
    fn new(series: SeriesId) -> Self {
        Self {
            series,
            generation: generation(),
            seals: Arc::new(AtomicUsize::new(0)),
            opens: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn seal_count(&self) -> usize {
        self.seals.load(Ordering::SeqCst)
    }

    fn open_count(&self) -> usize {
        self.opens.load(Ordering::SeqCst)
    }
}

impl LeaseForSeal for FakeAuthority {
    type Error = Infallible;

    async fn lease_for_seal(&self, series: &SeriesId, _units: SealingUnits) -> Result<SealLease, Self::Error> {
        assert_eq!(series, &self.series);
        self.seals.fetch_add(1, Ordering::SeqCst);
        let (data_key, naming_key) = derive_keys(
            &shares(),
            SealingAlgorithm::Aes256GcmHkdfSha256,
            &self.series,
            self.generation,
        )
        .expect("keys");
        Ok(SealLease::new(data_key, naming_key, wraps()))
    }
}

impl LeaseForOpen for FakeAuthority {
    type Error = Infallible;

    async fn lease_for_open(&self, key_ref: &DataKeyRef, wraps: &ShareWraps) -> Result<OpenLease, Self::Error> {
        assert_eq!(key_ref.series_id(), &self.series);
        assert_eq!(key_ref.generation(), self.generation);
        assert_eq!(wraps, &crate::wraps());
        self.opens.fetch_add(1, Ordering::SeqCst);
        let (data_key, _) = derive_keys(
            &shares(),
            SealingAlgorithm::Aes256GcmHkdfSha256,
            &self.series,
            self.generation,
        )
        .expect("keys");
        Ok(OpenLease::new(data_key, wraps.clone()))
    }
}

#[tokio::test]
async fn lease_boundaries_seal_and_open_whole_objects() {
    let sealer = LeasedSealer::new(Arc::new(FakeAuthority::new(files_context().series_id())));
    let opener = LeasedOpener::new(Arc::new(FakeAuthority::new(files_context().series_id())));

    let content = sealer.seal(&files_context(), b"file bytes").await.expect("seal");
    let opened = opener.open(&content, &files_context()).await.expect("open");

    assert_eq!(opened.as_slice(), b"file bytes");
}

#[tokio::test]
async fn lease_boundaries_scope_the_fake_authority_to_the_object_series() {
    let authority = Arc::new(FakeAuthority::new(files_context().series_id()));
    let sealer = LeasedSealer::new(authority.clone());
    let opener = LeasedOpener::new(authority.clone());

    let content = sealer.seal(&files_context(), b"file bytes").await.expect("seal");
    opener.open(&content, &files_context()).await.expect("open");

    assert_eq!(authority.seal_count(), 1);
    assert_eq!(authority.open_count(), 1);
}

#[tokio::test]
async fn leased_open_refuses_an_authority_lease_for_another_envelope() {
    struct WrongGeneration;

    impl LeaseForOpen for WrongGeneration {
        type Error = Infallible;

        async fn lease_for_open(&self, key_ref: &DataKeyRef, wraps: &ShareWraps) -> Result<OpenLease, Self::Error> {
            let generation = Generation::new(key_ref.generation().get() + 1).expect("generation");
            let (data_key, _) = derive_keys(
                &shares(),
                SealingAlgorithm::Aes256GcmHkdfSha256,
                key_ref.series_id(),
                generation,
            )
            .expect("keys");
            Ok(OpenLease::new(data_key, wraps.clone()))
        }
    }

    let authority = Arc::new(FakeAuthority::new(files_context().series_id()));
    let content = LeasedSealer::new(authority.clone())
        .seal(&files_context(), b"file bytes")
        .await
        .expect("seal");
    let error = LeasedOpener::new(WrongGeneration)
        .open(&content, &files_context())
        .await
        .expect_err("wrong generation must fail");
    assert!(matches!(error, LeasedOpenError::LeaseScope), "{error:?}");
}

#[tokio::test]
async fn leased_seal_surfaces_authority_failures() {
    #[derive(Debug, thiserror::Error)]
    #[error("authority unavailable")]
    struct UnavailableError;

    struct Failing;

    impl LeaseForSeal for Failing {
        type Error = UnavailableError;

        async fn lease_for_seal(&self, _series: &SeriesId, _units: SealingUnits) -> Result<SealLease, Self::Error> {
            Err(UnavailableError)
        }
    }

    let error = LeasedSealer::new(Failing)
        .seal(&files_context(), b"file bytes")
        .await
        .expect_err("authority failure must surface");
    assert!(matches!(error, LeasedSealError::Lease(UnavailableError)), "{error:?}");
}

#[tokio::test]
async fn leased_seal_refuses_a_wrong_series_lease() {
    struct WrongSeries;

    impl LeaseForSeal for WrongSeries {
        type Error = Infallible;

        async fn lease_for_seal(&self, requested: &SeriesId, units: SealingUnits) -> Result<SealLease, Self::Error> {
            assert_eq!(requested, &files_context().series_id());
            assert_eq!(units.get(), 1);
            let (data_key, naming_key) = keys(&series());
            Ok(SealLease::new(data_key, naming_key, wraps()))
        }
    }

    let result = LeasedSealer::new(WrongSeries)
        .seal(&files_context(), b"file bytes")
        .await;

    assert!(matches!(result, Err(LeasedSealError::LeaseScope)));
}

#[tokio::test]
async fn leased_open_refuses_a_wrong_series_envelope_before_requesting_a_lease() {
    let context = files_context();
    let authority = Arc::new(FakeAuthority::new(context.series_id()));
    let content = LeasedSealer::new(authority.clone())
        .seal(&context, b"file bytes")
        .await
        .expect("seal");

    let result = LeasedOpener::new(authority.clone())
        .open(&content, &crate::context())
        .await;

    assert!(matches!(
        result,
        Err(LeasedOpenError::Open(OpenError::SeriesMismatch { .. }))
    ));
    assert_eq!(authority.open_count(), 0);
}

#[tokio::test]
async fn leased_open_refuses_a_wrong_layout_before_requesting_a_lease() {
    let context = files_context();
    let wrong_layout = SealingContext::claim_blob(
        tenant(),
        "OBJ_files".parse::<ObjectStoreName>().expect("store"),
        ObjectName::new("imports/abc/1/nonce").expect("object"),
    );
    assert_eq!(wrong_layout.series_id(), context.series_id());

    let authority = Arc::new(FakeAuthority::new(context.series_id()));
    let content = Sealer::new(keys(&wrong_layout.series_id()).0, wraps())
        .seal(&wrong_layout, b"file bytes")
        .expect("seal");
    let error = LeasedOpener::new(authority.clone())
        .open(&content, &context)
        .await
        .expect_err("wrong layout must fail");

    assert!(
        matches!(
            error,
            LeasedOpenError::Open(OpenError::LayoutMismatch {
                expected: AadLayout::Object,
                found: AadLayout::ClaimBlob,
            })
        ),
        "{error:?}"
    );
    assert_eq!(authority.open_count(), 0);
}
