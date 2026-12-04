//! Short and crowded `@` file searches over a large index.
#![allow(missing_docs)]

use std::fmt::Write as _;
use std::hint::black_box;
use std::time::Duration;

use criterion::{Criterion, criterion_group, criterion_main};
use trogonai_harness_workspace::file_index::FileIndex;

const PACKAGES: usize = 400;
const FILES_PER_PACKAGE: usize = 250;
const PICKER_CAP: usize = 64;

fn large_index() -> FileIndex {
    let mut raw = String::new();
    for package in 0..PACKAGES {
        for file in 0..FILES_PER_PACKAGE {
            let stem = match file % 5 {
                0 => "state",
                1 => "stage",
                2 => "service",
                3 => "readme",
                _ => "module",
            };
            let _ = writeln!(raw, "crates/pkg{package}/src/nested/{stem}{file}.rs");
        }
        let _ = writeln!(raw, "crates/pkg{package}/s");
        let _ = writeln!(raw, "crates/pkg{package}/README.md");
    }
    FileIndex::from_raw(&raw)
}

fn search(c: &mut Criterion) {
    let index = large_index();
    let mut group = c.benchmark_group("file_index_search");
    group.sample_size(10);
    group.warm_up_time(Duration::from_millis(300));
    group.measurement_time(Duration::from_secs(2));
    for query in ["s", "st", "readme", "stat", "state", "readme.md"] {
        group.bench_function(query, |bench| {
            bench.iter(|| black_box(index.search(black_box(query), PICKER_CAP)));
        });
    }
    group.finish();
}

criterion_group!(benches, search);
criterion_main!(benches);
