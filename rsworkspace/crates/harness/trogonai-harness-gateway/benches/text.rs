//! Token estimation and secret masking over a large input.
#![allow(missing_docs)]

use std::hint::black_box;
use std::time::Duration;

use criterion::{Criterion, criterion_group, criterion_main};
use trogonai_harness_text::{StreamingEstimator, mask_secrets};

const INPUT_BYTES: usize = 256 * 1024;

fn large_input() -> String {
    let mut text = String::with_capacity(INPUT_BYTES + 128);
    while text.len() < INPUT_BYTES {
        text.push_str("the model reads this sentence before the secret. ");
    }
    text.truncate(INPUT_BYTES);
    let secret = " OPENAI_API_KEY=\x73k-live_abcdefghijklmnopqrstuvwxyz0123456789";
    text.replace_range(text.len() - secret.len().., secret);
    text
}

fn tune<'a>(c: &'a mut Criterion, name: &str) -> criterion::BenchmarkGroup<'a, criterion::measurement::WallTime> {
    let mut group = c.benchmark_group(name);
    group.sample_size(10);
    group.warm_up_time(Duration::from_millis(200));
    group.measurement_time(Duration::from_millis(500));
    group
}

fn estimate(c: &mut Criterion) {
    let text = large_input();
    let mut group = tune(c, "text_tokens");
    group.bench_function("estimate_256kib", |b| {
        b.iter(|| {
            let mut estimator = StreamingEstimator::new();
            estimator.consume(black_box(&text));
            black_box(estimator.estimate())
        });
    });
    group.finish();
}

fn mask(c: &mut Criterion) {
    let text = large_input();
    let mut group = tune(c, "text_secrets");
    group.bench_function("mask_256kib", |b| {
        b.iter(|| black_box(mask_secrets(black_box(&text)).redactions().len()));
    });
    group.finish();
}

criterion_group!(benches, estimate, mask);
criterion_main!(benches);
