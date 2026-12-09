//! How long sealing and opening a checkpoint archive takes.
//!
//! A CRIU checkpoint holds a sandbox's memory, so a realistic archive is tens
//! of megabytes. Run it unoptimised too (`cargo bench --profile dev`): the
//! cipher must stay fast in a debug build, where the test suites run.

use std::collections::BTreeMap;
use std::hint::black_box;

use criterion::{BatchSize, Criterion, Throughput};
use trogon_sandbox_docker_worker::{CHECKPOINT_NAME_ANNOTATION, CheckpointKey, CheckpointKeys, CheckpointPolicy};
use zeroize::Zeroizing;

type BenchResult<T> = Result<T, Box<dyn std::error::Error>>;

const ARCHIVE_BYTES: usize = 64 << 20;

fn checkpoint_encryption(criterion: &mut Criterion) -> BenchResult<()> {
    let keys = CheckpointKeys::new(
        Some(CheckpointKey::from_bytes(Zeroizing::new([7; 32]))),
        Vec::new(),
        CheckpointPolicy::RequireEncrypted,
    )?;
    let archive: Vec<u8> = (0..ARCHIVE_BYTES).map(|index| (index % 251) as u8).collect();
    let mut annotations = BTreeMap::from([(CHECKPOINT_NAME_ANNOTATION.to_owned(), "bench".to_owned())]);
    let sealed = keys.seal(archive.clone(), &mut annotations)?;

    let mut group = criterion.benchmark_group("checkpoint_encryption");
    group.throughput(Throughput::Bytes(ARCHIVE_BYTES as u64));
    group.sample_size(10);
    group.bench_function("seal_64_mib", |bench| {
        bench.iter_batched(
            || (archive.clone(), annotations.clone()),
            |(archive, mut annotations)| keys.seal(black_box(archive), &mut annotations),
            BatchSize::LargeInput,
        );
    });
    group.bench_function("open_64_mib", |bench| {
        bench.iter_batched(
            || sealed.clone(),
            |sealed| keys.open(black_box(sealed), &annotations),
            BatchSize::LargeInput,
        );
    });
    group.finish();
    Ok(())
}

fn main() -> BenchResult<()> {
    let mut criterion = Criterion::default().configure_from_args();
    checkpoint_encryption(&mut criterion)?;
    criterion.final_summary();
    Ok(())
}
