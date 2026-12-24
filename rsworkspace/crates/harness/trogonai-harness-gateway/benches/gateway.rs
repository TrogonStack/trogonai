//! Request-body encoding and streamed Chat Completions reduction.
#![allow(missing_docs, clippy::expect_used)]

use std::hint::black_box;
use std::time::Duration;

use criterion::{Criterion, criterion_group, criterion_main};
use trogonai_harness_contracts::{
    ProviderRequest, RequestData, RequestOptions, ToolChoice, ToolSelection, VerifiedImages,
};
use trogonai_harness_gateway::{
    ChatCompletionsLimits, ChatCompletionsStreamSink, FixedSource, consume_chat_completions_stream, request_body,
};
use trogonai_harness_host::CancelToken;
use trogonai_harness_types::{Message, ModelId};

fn tune<'a>(c: &'a mut Criterion, name: &str) -> criterion::BenchmarkGroup<'a, criterion::measurement::WallTime> {
    let mut group = c.benchmark_group(name);
    group.sample_size(10);
    group.warm_up_time(Duration::from_millis(200));
    group.measurement_time(Duration::from_millis(500));
    group
}

fn conversation() -> ProviderRequest {
    let mut messages = Vec::with_capacity(64);
    let body = "a".repeat(1024);
    for index in 0..64 {
        if index % 2 == 0 {
            messages.push(Message::user(body.clone()));
        } else {
            messages.push(Message::assistant(Some(body.clone()), Vec::new()));
        }
    }
    ProviderRequest {
        model: ModelId::new("anthropic/claude-sonnet-4").expect("model"),
        messages,
        tools: Vec::new(),
        selected_dynamic: Vec::new(),
        tool_choice: ToolChoice::Auto,
        options: RequestOptions::default(),
        images: VerifiedImages::none(),
    }
}

fn request(c: &mut Criterion) {
    let request = conversation();
    let mut group = tune(c, "gateway_request_body");
    group.bench_function("encode_64x1kib", |b| {
        b.iter(|| black_box(request_body(black_box(&request)).expect("body").len()));
    });
    group.finish();
}

struct Quiet;

impl ChatCompletionsStreamSink for Quiet {}

fn sse_body() -> String {
    let mut wire = String::new();
    for index in 0..64 {
        wire.push_str(&format!(
            "data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"word{index} \"}}}}]}}\n\n"
        ));
    }
    wire.push_str("data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n");
    wire
}

fn reduce(c: &mut Criterion) {
    let wire = sse_body();
    let request = RequestData {
        model: ModelId::new("opaque/local-model").expect("model"),
        instructions: vec![Message::system("stay brief")],
        messages: vec![Message::user("hi")],
        tools: ToolSelection::default(),
        tool_choice: ToolChoice::Auto,
        options: RequestOptions::default(),
        images: VerifiedImages::none(),
    };
    let mut group = tune(c, "gateway_stream_reduce");
    group.bench_function("sse_64_chunks", |b| {
        b.iter(|| {
            let mut source = FixedSource::chunked(black_box(wire.as_bytes()), wire.len());
            let mut sink = Quiet;
            let completion = consume_chat_completions_stream(
                &mut source,
                black_box(&request),
                ChatCompletionsLimits::default(),
                &mut sink,
                &CancelToken::new(),
            )
            .expect("stream");
            black_box(completion.content.as_ref().map(String::len))
        });
    });
    group.finish();
}

criterion_group!(benches, request, reduce);
criterion_main!(benches);
