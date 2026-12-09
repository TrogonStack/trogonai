//! Frame layout and terminal diff for a long transcript.
#![allow(missing_docs, clippy::expect_used)]

use std::hint::black_box;
use std::time::Duration;

use criterion::{Criterion, criterion_group, criterion_main};
use trogonai_harness_render::frame_layout::{
    ActivityState, BodyMode, FooterMeasurement, FramePlacementPolicy, PromptTurnReservation, SolveInput,
    TranscriptFlowPreview, solve,
};
use trogonai_harness_render::frame_scroll_plan::FrameDocumentAppend;
use trogonai_harness_render::terminal_diff::prepare_terminal_movement;
use trogonai_harness_terminal::engine::Grid;
use trogonai_harness_types::Layout;

fn tune<'a>(c: &'a mut Criterion, name: &str) -> criterion::BenchmarkGroup<'a, criterion::measurement::WallTime> {
    let mut group = c.benchmark_group(name);
    group.sample_size(10);
    group.warm_up_time(Duration::from_millis(200));
    group.measurement_time(Duration::from_millis(500));
    group
}

fn layout(c: &mut Criterion) {
    let input = SolveInput {
        terminal: Layout::from_geometry(40, 120, 36, 37, 38, 39, 40),
        owned_top: 1,
        footer: FooterMeasurement {
            natural_rows: 4,
            min_rows: 1,
            max_rows: 4,
            ..FooterMeasurement::default()
        },
        transcript: TranscriptFlowPreview {
            natural_visual_rows: 4_000,
            ..TranscriptFlowPreview::default()
        },
        activity: ActivityState::None,
        prompt_turn: PromptTurnReservation::default(),
        body_mode: BodyMode::Transcript,
        prior: trogonai_harness_render::frame_layout::CommittedLayoutSnapshot::default(),
        placement_policy: FramePlacementPolicy::CompactUntilFull,
    };
    let mut group = tune(c, "render_frame_layout");
    group.bench_function("transcript_4000_rows", |b| {
        b.iter(|| black_box(solve(black_box(input)).solved_frame_height));
    });
    group.finish();
}

fn filled_grid() -> Grid {
    let mut grid = Grid::new(120, 40).expect("grid");
    let mut bytes = Vec::new();
    for row in 0..200 {
        bytes.extend(format!("transcript line {row:04} keeps its place on the screen\r\n").into_bytes());
    }
    grid.feed(&bytes).expect("feed");
    grid
}

fn diff(c: &mut Criterion) {
    let grid = filled_grid();
    let append = FrameDocumentAppend {
        bytes: b"the next line arrived\r\nand then one more\r\n".to_vec(),
        start_row: 38,
        ..FrameDocumentAppend::default()
    };
    let mut group = tune(c, "render_terminal_diff");
    group.bench_function("append_on_120x40", |b| {
        b.iter(|| {
            black_box(
                prepare_terminal_movement(black_box(&grid), black_box(&append), 2, 120, 40)
                    .expect("movement")
                    .bytes
                    .len(),
            )
        });
    });
    group.finish();
}

criterion_group!(benches, layout, diff);
criterion_main!(benches);
