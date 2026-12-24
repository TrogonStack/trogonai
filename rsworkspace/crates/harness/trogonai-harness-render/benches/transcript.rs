//! Streaming into a transcript that already holds a large command listing.
//!
//! Retention used to rebuild its bookkeeping from every entry on each streamed
//! chunk, so a chunk cost grew with the transcript. This guards that a chunk
//! stays cheap however much output came before it.
#![allow(missing_docs, clippy::expect_used)]

use std::hint::black_box;
use std::time::{Duration, Instant};

use criterion::{Criterion, criterion_group, criterion_main};
use trogonai_harness_render::transcript_blocks::RawEntryClass;
use trogonai_harness_render::transcript_store::TranscriptStore;

#[path = "transcript/constants.rs"]
mod constants;
use constants::{CHUNK, LISTING_ROWS, RETENTION_CAP};

fn retention(c: &mut Criterion) {
    let mut store = TranscriptStore::new(RETENTION_CAP, RETENTION_CAP);
    for index in 0..LISTING_ROWS {
        store.append_raw_transcript_entry_classified(
            format!("entry-name-with-details-{index}\n").as_bytes(),
            RawEntryClass::CommandOutput,
        );
    }
    store.stream_assistant_chunk(b"Summary of the listing: ");
    // Criterion asks for more iterations the faster a chunk is, and every chunk
    // grows the streamed turn. Left alone, the turn reaches the cap and each
    // chunk starts evicting, which is a different and far slower path than
    // this measures. Each run starts again from a copy of the listing before
    // the chunks could fill half the room left under the cap.
    let chunks_per_listing = u64::try_from((RETENTION_CAP - store.retained_structured_bytes()) / CHUNK.len() / 2)
        .expect("the chunk count fits u64");

    let mut group = c.benchmark_group("transcript_retention");
    group.sample_size(10);
    group.warm_up_time(Duration::from_millis(200));
    group.measurement_time(Duration::from_millis(500));
    group.bench_function("stream_chunk_after_50k_entries", |b| {
        b.iter_custom(|iterations| {
            let mut measured = Duration::ZERO;
            let mut remaining = iterations;
            while remaining > 0 {
                let mut run = store.clone();
                let chunks = remaining.min(chunks_per_listing);
                let started = Instant::now();
                for _ in 0..chunks {
                    black_box(run.stream_assistant_chunk(black_box(CHUNK)));
                }
                measured += started.elapsed();
                remaining -= chunks;
            }
            measured
        });
    });
    group.finish();
}

criterion_group!(benches, retention);
criterion_main!(benches);
