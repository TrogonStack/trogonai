//! Visual layout of a long transcript in the composer width.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#![allow(missing_docs)]

use std::hint::black_box;
use std::time::Duration;

use criterion::{Criterion, criterion_group, criterion_main};
use trogonai_harness_tui::visual_layout::{self, Source};

fn tune<'a>(c: &'a mut Criterion, name: &str) -> criterion::BenchmarkGroup<'a, criterion::measurement::WallTime> {
    let mut group = c.benchmark_group(name);
    group.sample_size(10);
    group.warm_up_time(Duration::from_millis(200));
    group.measurement_time(Duration::from_millis(500));
    group
}

fn transcript() -> Vec<u8> {
    let mut bytes = Vec::new();
    for row in 0..2_000 {
        bytes.extend(
            format!("line {row:04} of a transcript that wraps near the right edge of a wide terminal\n").into_bytes(),
        );
    }
    bytes
}

fn layout(c: &mut Criterion) {
    let bytes = transcript();
    let mut group = tune(c, "tui_visual_layout");
    group.bench_function("transcript_2000_lines", |b| {
        b.iter(|| {
            let source = Source::new(black_box(&bytes), bytes.len(), 120);
            black_box(visual_layout::summarize(source, None).total_rows)
        });
    });
    group.finish();
}

criterion_group!(benches, layout);
criterion_main!(benches);
