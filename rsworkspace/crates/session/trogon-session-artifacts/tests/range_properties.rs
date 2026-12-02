#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use proptest::prelude::*;
use tokio::io::AsyncReadExt;
use trogon_session_artifacts::{
    ChunkManifest, ChunkSize, RangeCap, RangeCheckError, RangeError, RangePlan, RangeRequest, Verification, check_range,
};
use trogonai_proto::session_contracts::trogonai::session::sessions::artifacts::v1alpha1::RangeVerifiability;

/// An available artifact and a read of it. Offsets and lengths reach past the end of the artifact
/// so that refusals are generated too.
#[derive(Debug, Clone)]
struct Case {
    artifact: Vec<u8>,
    chunk: u64,
    offset: u64,
    length: u64,
    cap: u64,
    verification: Verification,
}

fn case() -> impl Strategy<Value = Case> {
    (prop::collection::vec(any::<u8>(), 1..96), 1..16u64, 1..48u64)
        .prop_flat_map(|(artifact, chunk, cap)| {
            let size = artifact.len() as u64;
            (
                Just(artifact),
                Just(chunk),
                0..size + 4,
                1..cap + 4,
                Just(cap),
                prop_oneof![Just(Verification::Required), Just(Verification::NotRequired)],
            )
        })
        .prop_map(|(artifact, chunk, offset, length, cap, verification)| Case {
            artifact,
            chunk,
            offset,
            length,
            cap,
            verification,
        })
}

impl Case {
    fn size(&self) -> u64 {
        self.artifact.len() as u64
    }

    fn chunk_size(&self) -> ChunkSize {
        ChunkSize::new(self.chunk).unwrap()
    }

    fn plan(&self, chunk_size: Option<ChunkSize>) -> Result<RangePlan, RangeError> {
        let request = RangeRequest::new(self.offset, self.length, self.verification).unwrap();
        RangePlan::new(&request, self.size(), chunk_size, RangeCap::new(self.cap).unwrap())
    }

    fn requested_end(&self) -> u64 {
        (self.offset + self.length).min(self.size())
    }

    fn served<'a>(&'a self, plan: &RangePlan) -> &'a [u8] {
        &self.artifact[plan.start() as usize..plan.end() as usize]
    }
}

fn hash(reader: impl tokio::io::AsyncRead + Unpin, chunk_size: ChunkSize) -> ChunkManifest {
    let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let mut reader = reader;
    runtime.block_on(ChunkManifest::hash(&mut reader, chunk_size)).unwrap()
}

proptest! {
    /// Whatever the mode, a plan serves a non-empty range of the artifact that starts at or before
    /// the requested offset, contains it, and fits under the cap. A caller resuming from the end of
    /// what it was served always makes progress.
    #[test]
    fn a_plan_serves_bytes_of_the_artifact_that_include_the_requested_offset(case in case(), manifest in any::<bool>()) {
        let chunk_size = manifest.then(|| case.chunk_size());
        let Ok(plan) = case.plan(chunk_size) else { return Ok(()) };
        prop_assert!(plan.start() <= case.offset && case.offset < plan.end());
        prop_assert!(plan.end() <= case.size());
        prop_assert!(plan.len() <= case.cap);
        prop_assert_eq!(plan.len(), plan.end() - plan.start());
    }

    /// Refusals happen exactly when the doc says they do, and in that order.
    #[test]
    fn a_plan_is_refused_only_for_the_documented_reasons(case in case(), manifest in any::<bool>()) {
        let chunk_size = manifest.then(|| case.chunk_size());
        let expected = if case.offset >= case.size() {
            Some(RangeError::PastEnd { offset: case.offset, size_bytes: case.size() })
        } else if case.length > case.cap {
            Some(RangeError::TooLarge { requested: case.length, max: case.cap })
        } else if case.verification == Verification::Required && !manifest {
            Some(RangeError::VerificationUnavailable)
        } else if case.verification == Verification::Required && case.chunk > case.cap {
            Some(RangeError::ChunkExceedsCap { chunk_size: case.chunk, max: case.cap })
        } else {
            None
        };
        prop_assert_eq!(case.plan(chunk_size).err(), expected);
    }

    /// Without a verification requirement the server serves exactly the requested bytes, cut at
    /// the end of the artifact, and labels them by whether they happen to fall on chunk bounds.
    #[test]
    fn an_unverified_plan_serves_the_request_and_labels_it(mut case in case(), manifest in any::<bool>()) {
        case.verification = Verification::NotRequired;
        let chunk_size = manifest.then(|| case.chunk_size());
        let Ok(plan) = case.plan(chunk_size) else { return Ok(()) };
        prop_assert_eq!((plan.start(), plan.end()), (case.offset, case.requested_end()));
        let expected = match chunk_size {
            None => RangeVerifiability::RANGE_VERIFIABILITY_NO_MANIFEST,
            Some(chunk) if chunk.aligns(plan.start(), plan.end(), case.size()) => RangeVerifiability::RANGE_VERIFIABILITY_VERIFIABLE,
            Some(_) => RangeVerifiability::RANGE_VERIFIABILITY_RANGE_NOT_ALIGNED,
        };
        prop_assert_eq!(plan.verifiability(), expected);
    }

    /// A required verification is served as whole chunks. It covers the whole request unless the
    /// cap stops it, and then it stops at the last whole chunk under the cap.
    #[test]
    fn a_verified_plan_serves_whole_chunks_covering_as_much_as_the_cap_allows(mut case in case()) {
        case.verification = Verification::Required;
        let chunk = case.chunk_size();
        let Ok(plan) = case.plan(Some(chunk)) else { return Ok(()) };
        prop_assert_eq!(plan.verifiability(), RangeVerifiability::RANGE_VERIFIABILITY_VERIFIABLE);
        prop_assert!(chunk.aligns(plan.start(), plan.end(), case.size()));
        prop_assert!(case.offset - plan.start() < case.chunk);
        let under_cap = plan.start() + case.cap / case.chunk * case.chunk;
        prop_assert!(plan.end() >= case.requested_end().min(under_cap));
    }

    /// The caller's check accepts exactly the served ranges the plan labelled verifiable.
    #[test]
    fn the_caller_accepts_honest_bytes_exactly_when_the_plan_says_verifiable(case in case()) {
        let chunk = case.chunk_size();
        let Ok(plan) = case.plan(Some(chunk)) else { return Ok(()) };
        let manifest = hash(case.artifact.as_slice(), chunk);
        let checked = check_range(&support::trusted(&manifest), plan.start(), case.served(&plan));
        match plan.verifiability() {
            RangeVerifiability::RANGE_VERIFIABILITY_VERIFIABLE => prop_assert!(checked.is_ok(), "{:?}", checked),
            _ => prop_assert!(matches!(checked, Err(RangeCheckError::NotAligned { .. })), "{:?}", checked),
        }
    }

    /// Any changed byte in a verifiable range is caught, and blamed on the chunk that holds it.
    #[test]
    fn the_caller_rejects_any_changed_byte(mut case in case(), position in any::<prop::sample::Index>(), flip in 1..=255u8) {
        case.verification = Verification::Required;
        let chunk = case.chunk_size();
        let Ok(plan) = case.plan(Some(chunk)) else { return Ok(()) };
        let manifest = hash(case.artifact.as_slice(), chunk);
        let mut content = case.served(&plan).to_vec();
        let position = position.index(content.len());
        content[position] ^= flip;
        let checked = check_range(&support::trusted(&manifest), plan.start(), &content);
        let index = (plan.start() + position as u64) / case.chunk;
        prop_assert!(matches!(checked, Err(RangeCheckError::ChunkMismatch { index: i }) if i == index), "{:?}", checked);
    }

    /// The manifest does not depend on how the reader splits the artifact, has the chunk count its
    /// size implies, and survives the wire.
    #[test]
    fn the_manifest_is_independent_of_read_boundaries(artifact in prop::collection::vec(any::<u8>(), 0..96), chunk in 1..20u64, split in any::<prop::sample::Index>()) {
        let chunk = ChunkSize::new(chunk).unwrap();
        let whole = hash(artifact.as_slice(), chunk);
        let split = split.index(artifact.len() + 1);
        let pieces = hash(artifact[..split].chain(&artifact[split..]), chunk);
        prop_assert_eq!(&pieces, &whole);
        prop_assert_eq!(whole.size_bytes(), artifact.len() as u64);
        prop_assert_eq!(whole.chunk_digests().len() as u64, chunk.chunks_in(whole.size_bytes()));
        prop_assert_eq!(ChunkManifest::from_wire(&whole.to_wire("a1")).unwrap(), whole);
    }
}
