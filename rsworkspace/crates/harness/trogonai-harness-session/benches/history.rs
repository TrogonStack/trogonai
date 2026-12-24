//! History append, snapshot, and conversation-log replay.
#![allow(missing_docs)]
#![allow(clippy::expect_used)]

use std::hint::black_box;
use std::time::Duration;

use criterion::{Criterion, criterion_group, criterion_main};
use trogonai_harness_session::conversation_event::{
    ConversationAssistant, ConversationEnvelope, ConversationEvent, ConversationTurnCompleted, ConversationUser,
    encode_conversation_frame,
};
use trogonai_harness_session::conversation_frame::CONVERSATION_SCHEMA_VERSION;
use trogonai_harness_session::conversation_replay::replay_conversation_history;
use trogonai_harness_session::runtime::SessionRuntime;

const TURNS: u64 = 200;

fn tune<'a>(c: &'a mut Criterion, name: &str) -> criterion::BenchmarkGroup<'a, criterion::measurement::WallTime> {
    let mut group = c.benchmark_group(name);
    group.sample_size(10);
    group.warm_up_time(Duration::from_millis(200));
    group.measurement_time(Duration::from_millis(500));
    group
}

fn session() -> SessionRuntime {
    SessionRuntime::new(10_000)
}

fn append(c: &mut Criterion) {
    let mut group = tune(c, "session_history");
    group.bench_function("append_200", |b| {
        b.iter(|| {
            let mut runtime = session();
            for _ in 0..TURNS {
                runtime.append_assistant_history_turn("what changed", "the file did");
            }
            black_box(runtime.history_len())
        });
    });
    group.finish();
}

fn snapshot(c: &mut Criterion) {
    let mut runtime = session();
    for _ in 0..TURNS {
        runtime.append_assistant_history_turn("what changed", "the file did");
    }
    let mut group = tune(c, "session_history");
    group.bench_function("snapshot_200", |b| {
        b.iter(|| black_box(runtime.snapshot_history().len()));
    });
    group.finish();
}

fn log() -> String {
    let mut out = String::new();
    let mut seq = 1u64;
    for index in 0..TURNS {
        let frames = [
            ConversationEvent::User(ConversationUser {
                text: format!("question {index}"),
                images: Vec::new(),
                work_id: None,
                message_id: None,
                operations: Vec::new(),
            }),
            ConversationEvent::Assistant(ConversationAssistant {
                text: format!("answer {index}"),
                provider_replay: None,
                standalone_response: false,
            }),
            ConversationEvent::TurnCompleted(ConversationTurnCompleted {
                definition: None,
                files: Vec::new(),
                turn_summary: None,
            }),
        ];
        for event in frames {
            let frame = encode_conversation_frame(&ConversationEnvelope {
                compatibility_usage_totals: None,
                schema_version: CONVERSATION_SCHEMA_VERSION,
                seq,
                timestamp_ms: 1,
                event,
            })
            .expect("frame");
            seq += 1;
            out.push_str(&frame);
        }
    }
    out
}

fn replay(c: &mut Criterion) {
    let text = log();
    let length = u64::try_from(text.len()).expect("length");
    let mut group = tune(c, "session_history");
    group.bench_function("replay_200", |b| {
        b.iter(|| {
            let (history, _, _) = replay_conversation_history(black_box(&text), length, None).expect("replay");
            black_box(history.len())
        });
    });
    group.finish();
}

criterion_group!(benches, append, snapshot, replay);
criterion_main!(benches);
