#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use buffa::EnumValue;
use bytes::Bytes;
use sha2::{Digest as _, Sha256};
use trogon_nats::jetstream::mocks::MockObjectStore;
use trogon_session_artifacts::{
    ChunkManifest, ChunkSize, RangeCap, RangeCheckError, RangeError, RangePlan, RangeReadError, RangeRequest,
    TrustedManifest, TrustedManifestError, Verification, check_range, read_range,
};
use trogonai_proto::session_contracts::trogonai::session::sessions::artifacts::v1alpha1::{
    ArtifactErrorCode, RangeVerifiability, VerificationRequirement,
};
use trogonai_proto::session_contracts::trogonai::session::sessions::v1alpha1::StoredArtifact;

const CHUNK: u64 = 4;
// Ten bytes in chunks of four: [0, 4), [4, 8), [8, 10).
const ARTIFACT: &[u8] = b"0123456789";

fn chunk() -> ChunkSize {
    ChunkSize::new(CHUNK).unwrap()
}

fn plan(
    offset: u64,
    length: u64,
    verification: Verification,
    chunks: Option<ChunkSize>,
    cap: u64,
) -> Result<RangePlan, RangeError> {
    let request = RangeRequest::new(offset, length, verification)?;
    RangePlan::new(&request, ARTIFACT.len() as u64, chunks, RangeCap::new(cap).unwrap())
}

fn verified_plan(offset: u64, length: u64) -> RangePlan {
    plan(offset, length, Verification::Required, Some(chunk()), 64).unwrap()
}

fn served(plan: &RangePlan) -> (u64, u64, RangeVerifiability) {
    (plan.start(), plan.end(), plan.verifiability())
}

async fn manifest() -> ChunkManifest {
    ChunkManifest::hash(&mut &ARTIFACT[..], chunk()).await.unwrap()
}

#[test]
fn zero_length_and_offsets_past_the_end_are_not_satisfiable() {
    for (offset, length) in [(0, 0), (10, 1), (11, 1)] {
        let error = plan(offset, length, Verification::NotRequired, None, 64).unwrap_err();
        assert_eq!(
            error.code(),
            ArtifactErrorCode::ARTIFACT_ERROR_CODE_RANGE_NOT_SATISFIABLE,
            "{offset}+{length}"
        );
    }
}

#[test]
fn a_length_over_the_cap_is_refused_with_the_maximum() {
    let error = plan(0, 9, Verification::NotRequired, None, 8).unwrap_err();
    assert_eq!(error, RangeError::TooLarge { requested: 9, max: 8 });
    let wire = error.to_wire();
    assert_eq!(wire.code, ArtifactErrorCode::ARTIFACT_ERROR_CODE_RANGE_TOO_LARGE);
    assert!(wire.message.contains("maximum of 8 bytes"), "{}", wire.message);
}

#[test]
fn required_verification_without_a_manifest_is_refused() {
    let error = plan(0, 4, Verification::Required, None, 64).unwrap_err();
    assert_eq!(
        error.code(),
        ArtifactErrorCode::ARTIFACT_ERROR_CODE_VERIFICATION_UNAVAILABLE
    );
}

#[test]
fn an_unverified_read_without_a_manifest_serves_exactly_what_fits() {
    let unverified = plan(3, 100, Verification::NotRequired, None, 100).unwrap();
    assert_eq!(
        served(&unverified),
        (3, 10, RangeVerifiability::RANGE_VERIFIABILITY_NO_MANIFEST)
    );
}

#[test]
fn a_verified_read_widens_to_whole_chunks() {
    // Bytes 5..7 lie inside the second chunk, which is served whole.
    assert_eq!(
        served(&verified_plan(5, 2)),
        (4, 8, RangeVerifiability::RANGE_VERIFIABILITY_VERIFIABLE)
    );
    // A range that reaches the short last chunk ends at the end of the artifact.
    assert_eq!(
        served(&verified_plan(3, 6)),
        (0, 10, RangeVerifiability::RANGE_VERIFIABILITY_VERIFIABLE)
    );
}

#[test]
fn a_verified_read_stops_at_the_last_whole_chunk_under_the_cap() {
    // Widening 3..9 gives 0..10, but a cap of 9 holds only two whole chunks.
    let capped = plan(3, 6, Verification::Required, Some(chunk()), 9).unwrap();
    assert_eq!(
        served(&capped),
        (0, 8, RangeVerifiability::RANGE_VERIFIABILITY_VERIFIABLE)
    );
    let error = plan(0, 1, Verification::Required, Some(chunk()), 3).unwrap_err();
    assert_eq!(
        error,
        RangeError::ChunkExceedsCap {
            chunk_size: CHUNK,
            max: 3
        }
    );
}

#[test]
fn an_unverified_read_with_a_manifest_reports_whether_it_happens_to_align() {
    let aligned = plan(4, 6, Verification::NotRequired, Some(chunk()), 64).unwrap();
    assert_eq!(
        served(&aligned),
        (4, 10, RangeVerifiability::RANGE_VERIFIABILITY_VERIFIABLE)
    );
    let unaligned = plan(5, 2, Verification::NotRequired, Some(chunk()), 64).unwrap();
    assert_eq!(
        served(&unaligned),
        (5, 7, RangeVerifiability::RANGE_VERIFIABILITY_RANGE_NOT_ALIGNED)
    );
}

#[test]
fn unset_and_unknown_verification_mean_required() {
    assert_eq!(Verification::from_wire(None), Verification::Required);
    assert_eq!(
        Verification::from_wire(Some(EnumValue::Unknown(99))),
        Verification::Required
    );
    assert_eq!(
        Verification::from_wire(Some(
            VerificationRequirement::VERIFICATION_REQUIREMENT_NOT_REQUIRED.into()
        )),
        Verification::NotRequired
    );
}

#[tokio::test]
async fn the_manifest_round_trips_and_its_digest_covers_the_chunk_digests() {
    let manifest = manifest().await;
    assert_eq!(manifest.size_bytes(), 10);
    assert_eq!(manifest.chunk_digests().len(), 3);
    assert_eq!(ChunkManifest::from_wire(&manifest.to_wire("a1")).unwrap(), manifest);
    let logged = manifest.content_chunks();
    assert_eq!(
        logged.manifest_digest.as_option().unwrap().value,
        manifest.digest().to_vec()
    );

    let mut truncated = manifest.to_wire("a1");
    truncated.chunk_digests.pop();
    assert!(ChunkManifest::from_wire(&truncated).is_err());
}

#[tokio::test]
async fn an_empty_artifact_has_no_chunks() {
    let manifest = ChunkManifest::hash(&mut &b""[..], chunk()).await.unwrap();
    assert_eq!((manifest.size_bytes(), manifest.chunk_digests().len()), (0, 0));
}

#[tokio::test]
async fn a_planned_read_serves_the_planned_bytes_and_the_caller_can_check_them() {
    let store = MockObjectStore::new();
    store.seed("artifact", Bytes::from_static(ARTIFACT));
    let manifest = manifest().await;
    let plan = verified_plan(5, 4);
    let content = read_range(&store, "artifact", &plan).await.unwrap();
    assert_eq!(content, b"456789");
    check_range(&support::trusted(&manifest), plan.start(), &content).unwrap();
}

#[tokio::test]
async fn the_caller_rejects_wrong_bytes_and_unaligned_ranges() {
    let trusted = support::trusted(&manifest().await);

    let error = check_range(&trusted, 4, b"4X67").unwrap_err();
    assert!(
        matches!(error, RangeCheckError::ChunkMismatch { index: 1 }),
        "{error:?}"
    );

    let error = check_range(&trusted, 5, b"56").unwrap_err();
    assert!(
        matches!(error, RangeCheckError::NotAligned { start: 5, end: 7 }),
        "{error:?}"
    );
}

#[tokio::test]
async fn the_caller_rejects_a_manifest_the_log_did_not_record() {
    let logged = support::recorded(&manifest().await);
    // A store serving other bytes can serve a manifest that agrees with them. The log catches it.
    let forged = ChunkManifest::hash(&mut &b"01234X6789"[..], chunk()).await.unwrap();
    let error = TrustedManifest::establish(&logged, &forged.to_wire("a1")).unwrap_err();
    assert!(matches!(error, TrustedManifestError::ManifestMismatch), "{error:?}");
}

#[tokio::test]
async fn an_object_shorter_than_the_plan_is_reported_as_truncated() {
    let store = MockObjectStore::new();
    store.seed("artifact", Bytes::from_static(b"012345"));
    let plan = verified_plan(4, 6);
    let error = read_range(&store, "artifact", &plan).await.unwrap_err();
    assert!(
        matches!(
            error,
            RangeReadError::Truncated {
                expected_end: 10,
                actual_end: 6
            }
        ),
        "{error:?}"
    );
}

#[tokio::test]
async fn the_caller_takes_the_size_from_the_log_not_the_served_manifest() {
    let manifest = manifest().await;
    let logged = support::recorded(&manifest);
    // The manifest digest covers only the chunk digests. A store can change the size it reports
    // without changing the chunk count, and the digest still matches.
    let mut resized = manifest.to_wire("a1");
    resized.size_bytes = 12;
    let error = TrustedManifest::establish(&logged, &resized).unwrap_err();
    assert!(
        matches!(error, TrustedManifestError::SizeMismatch { logged: 10, served: 12 }),
        "{error:?}"
    );
}

#[tokio::test]
async fn an_artifact_logged_without_chunks_cannot_be_checked() {
    let manifest = manifest().await;
    let logged = StoredArtifact {
        size_bytes: manifest.size_bytes(),
        ..Default::default()
    };
    let error = TrustedManifest::establish(&logged, &manifest.to_wire("a1")).unwrap_err();
    assert!(matches!(error, TrustedManifestError::NoManifest), "{error:?}");
}

#[tokio::test]
async fn chunks_larger_than_one_read_hash_as_a_whole() {
    let artifact: Vec<u8> = (0..250_000u32).map(|byte| byte as u8).collect();
    let chunk = ChunkSize::new(100_000).unwrap();
    let manifest = ChunkManifest::hash(&mut artifact.as_slice(), chunk).await.unwrap();
    let expected: Vec<[u8; 32]> = artifact
        .chunks(100_000)
        .map(|bytes| Sha256::digest(bytes).into())
        .collect();
    assert_eq!(manifest.chunk_digests(), expected.as_slice());
}
