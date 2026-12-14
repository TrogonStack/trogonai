//! The OTLP exporter component against a loopback collector, so nothing here
//! reaches the internet.
//!
//! These need `target/components/trogonai-otlp-exporter.wasm` (`mise run
//! component-otlp-exporter`). They are ignored by default for that reason;
//! run them with `--ignored` after building it.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::num::NonZeroU64;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use prost::Message;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use trogonai_harness_host::Entropy;
use trogonai_harness_host_native::ComponentCode;
use trogonai_harness_host_native::otlp_export::types::ExportError;
use trogonai_harness_host_native::otlp_export::{ExporterConfig, OtlpExport, OtlpExporterComponent, exporter_engine};
use trogonai_harness_telemetry::TelemetrySink;
use trogonai_harness_telemetry::{
    ContextRuleAction, ContextRuleLoadReason, ContextRuleRecord, ContextRuleScope, ModelCallRecord, ModelPurpose,
    SpanMint, SpanPosition, TelemetryRecord, TelemetryScope, ToolCallRecord, ToolKind, ToolOutcome, TurnFinishedRecord,
    TurnOutcome, TurnStartedRecord,
};
use trogonai_harness_types::skill_use::SkillUse;
use trogonai_harness_types::{ProviderUsage, SessionId, ToolCallId, ToolName};

/// One request the collector received.
#[derive(Debug, Clone)]
struct Received {
    method: String,
    path: String,
    content_type: String,
    body: Vec<u8>,
}

/// What the collector does with one request to a path.
#[derive(Debug, Clone, Copy)]
enum Answer {
    /// This status, with these extra header lines.
    Status(u16, &'static str),
    /// Read the request and never answer, as a collector that has hung does.
    Stall,
}

/// A loopback collector that answers each request to a path with the next
/// answer scripted for that path, then with `200` once those run out. The
/// script is per path because the exporter sends the signals at once, so the
/// order requests arrive in is not fixed.
struct Collector {
    port: u16,
    received: Arc<Mutex<Vec<Received>>>,
}

impl Collector {
    async fn start(script: Vec<(&'static str, Answer)>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("address").port();
        let received = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&received);
        let script = Arc::new(Mutex::new(script));
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let seen = Arc::clone(&seen);
                let script = Arc::clone(&script);
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    let mut chunk = [0_u8; 4096];
                    let head_end = loop {
                        if let Some(at) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                            break at + 4;
                        }
                        match stream.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(read) => request.extend_from_slice(&chunk[..read]),
                        }
                    };
                    let head = String::from_utf8_lossy(&request[..head_end]).into_owned();
                    let header = |name: &str| {
                        head.lines()
                            .find_map(|line| {
                                let (key, value) = line.split_once(':')?;
                                key.trim().eq_ignore_ascii_case(name).then(|| value.trim().to_owned())
                            })
                            .unwrap_or_default()
                    };
                    let length: usize = header("content-length").parse().unwrap_or(0);
                    while request.len() < head_end + length {
                        match stream.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(read) => request.extend_from_slice(&chunk[..read]),
                        }
                    }
                    let mut words = head.split_whitespace();
                    let method = words.next().unwrap_or_default().to_owned();
                    let path = words.next().unwrap_or_default().to_owned();
                    let answer = {
                        let mut script = script.lock().expect("script");
                        script
                            .iter()
                            .position(|(scripted, _)| *scripted == path)
                            .map_or(Answer::Status(200, ""), |at| script.remove(at).1)
                    };
                    seen.lock().expect("received").push(Received {
                        method,
                        path,
                        content_type: header("content-type"),
                        body: request[head_end..head_end + length].to_vec(),
                    });
                    let Answer::Status(status, extra) = answer else {
                        // Hold the connection open without a word until the
                        // exporter gives up on it.
                        let _ = stream.read(&mut chunk).await;
                        return;
                    };
                    let response = format!(
                        "HTTP/1.1 {status} Scripted\r\nContent-Type: application/x-protobuf\r\n{extra}Content-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        Self { port, received }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    fn received(&self) -> Vec<Received> {
        self.received.lock().expect("received").clone()
    }

    /// The path of every request received, sorted: the exporter sends the
    /// signals at once, so arrival order is not fixed.
    fn paths(&self) -> Vec<String> {
        let mut paths: Vec<String> = self.received().into_iter().map(|request| request.path).collect();
        paths.sort();
        paths
    }
}

struct Counting(AtomicU8);

impl Entropy for Counting {
    fn fill(&self, bytes: &mut [u8]) {
        for byte in bytes {
            *byte = self.0.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        }
    }
}

fn config(collector: &Collector) -> ExporterConfig {
    ExporterConfig {
        traces_endpoint: Some(collector.url("/v1/traces")),
        metrics_endpoint: Some(collector.url("/v1/metrics")),
        logs_endpoint: None,
        headers: Vec::new(),
        timeout: Duration::from_secs(10),
        resource: vec![("service.name".to_owned(), "exporter-under-test".to_owned())],
        agent_name: "trogonai".to_owned(),
    }
}

fn artifact() -> Vec<u8> {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../target/components/trogonai-otlp-exporter.wasm");
    std::fs::read(&path).expect("needs target/components/trogonai-otlp-exporter.wasm")
}

/// Keeps the engine's epoch moving while a test drives an instance directly,
/// as the export thread does for [`OtlpExport`].
struct Ticker(Arc<std::sync::atomic::AtomicBool>);

impl Ticker {
    fn start(engine: &wasmtime::Engine) -> Self {
        let running = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let engine = engine.clone();
        let ticking = Arc::clone(&running);
        std::thread::spawn(move || {
            while ticking.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(10));
                engine.increment_epoch();
            }
        });
        Self(running)
    }
}

impl Drop for Ticker {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

async fn loaded(config: &ExporterConfig) -> (OtlpExporterComponent, Ticker) {
    let engine = exporter_engine().expect("an engine");
    let ticker = Ticker::start(&engine);
    let exporter = OtlpExporterComponent::load(&engine, &ComponentCode::from(artifact()), config)
        .await
        .expect("the exporter loads");
    (exporter, ticker)
}

fn scope() -> TelemetryScope {
    TelemetryScope {
        session: Some(SessionId::new("exporter-session").unwrap()),
        turn: Some(NonZeroU64::MIN),
        step: Some(NonZeroU64::MIN),
        subagent: None,
    }
}

/// The definition every test turn ran under.
const AGENT_VERSION: &str = "sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";

/// The model profile every test turn ran under.
const MODEL_PROFILE: &str = "model/zai/glm-5.2";

/// A whole turn: its opening, one request, one tool call and its ending.
fn turn() -> (TurnStartedRecord, Vec<TelemetryRecord>) {
    let entropy = Counting(AtomicU8::new(0));
    let mint = SpanMint::new(&entropy);
    let root = SpanPosition {
        context: mint.root(),
        parent: None,
    };
    let child = || SpanPosition {
        context: mint.child_of(&root.context),
        parent: Some(root.context.span_id),
    };
    let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    let started = TurnStartedRecord {
        span: root,
        scope: scope(),
        started_at: at,
        trace_state: None,
        previous_turn: None,
        agent_version: Some(AGENT_VERSION.to_owned()),
        model_profile: Some(MODEL_PROFILE.to_owned()),
    };
    let records = vec![
        TelemetryRecord::TurnStarted(started.clone()),
        TelemetryRecord::ModelCall(Box::new(ModelCallRecord {
            span: child(),
            scope: scope(),
            started_at: at,
            duration: Duration::from_millis(800),
            first_output_at: Some(at + Duration::from_millis(200)),
            purpose: ModelPurpose::Agent,
            attempt: 1,
            provider: Some("anthropic".to_owned()),
            requested_model: "a-model".to_owned(),
            response_model: None,
            response_id: None,
            usage: Some(ProviderUsage {
                input_tokens: Some(1_000),
                output_tokens: Some(50),
                ..ProviderUsage::default()
            }),
            finish_reason: Some("tool_calls".to_owned()),
            failure: None,
        })),
        TelemetryRecord::ToolCall(ToolCallRecord {
            span: child(),
            scope: scope(),
            started_at: at + Duration::from_secs(1),
            duration: Duration::from_millis(30),
            tool: ToolName::new("read_file").unwrap(),
            call_id: ToolCallId::new("call-1").unwrap(),
            kind: ToolKind::Builtin,
            outcome: ToolOutcome::Succeeded,
            skill: None,
        }),
        TelemetryRecord::TurnFinished(TurnFinishedRecord {
            span: root,
            scope: scope(),
            started_at: at,
            duration: Duration::from_secs(3),
            outcome: TurnOutcome::Completed,
            agent_version: Some(AGENT_VERSION.to_owned()),
            model_profile: Some(MODEL_PROFILE.to_owned()),
        }),
    ];
    (started, records)
}

/// `AGENTS.md`, loaded at the start of the turn `started` opened.
fn context_rule(started: &TurnStartedRecord) -> TelemetryRecord {
    TelemetryRecord::ContextRule(ContextRuleRecord {
        within: started.span.context,
        scope: scope(),
        at: started.started_at,
        path: "AGENTS.md".to_owned(),
        rule_scope: Some(ContextRuleScope::Workspace),
        load_reason: ContextRuleLoadReason::TurnStart,
        action: ContextRuleAction::Loaded {
            bytes: 30,
            revision: "ab".repeat(32),
        },
    })
}

fn span_names(body: &[u8]) -> Vec<String> {
    ExportTraceServiceRequest::decode(body)
        .expect("a trace request")
        .resource_spans
        .into_iter()
        .flat_map(|resource| resource.scope_spans)
        .flat_map(|scope| scope.spans)
        .map(|span| span.name)
        .collect()
}

#[tokio::test]
#[ignore = "needs target/components/trogonai-otlp-exporter.wasm"]
async fn a_skill_resource_read_reaches_the_collector_named_for_the_skill_and_the_resource()
-> Result<(), Box<dyn std::error::Error>> {
    let collector = Collector::start(Vec::new()).await;
    let (mut exporter, _ticker) = loaded(&config(&collector)).await;
    let (started, _) = turn();
    let load = TelemetryRecord::ToolCall(ToolCallRecord {
        span: SpanPosition {
            context: SpanMint::new(&Counting(AtomicU8::new(40))).child_of(&started.span.context),
            parent: Some(started.span.context.span_id),
        },
        scope: scope(),
        started_at: started.started_at,
        duration: Duration::from_millis(5),
        tool: ToolName::new("skill").unwrap(),
        call_id: ToolCallId::new("call-skill").unwrap(),
        kind: ToolKind::Builtin,
        outcome: ToolOutcome::Succeeded,
        skill: Some(SkillUse::reading("code-review", "references/review_policy.md")),
    });

    exporter.send(&[load]).await?.expect("the export is accepted");

    let received = collector.received();
    let traces = received
        .iter()
        .find(|request| request.path == "/v1/traces")
        .expect("a traces request");
    let span = ExportTraceServiceRequest::decode(traces.body.as_slice())?
        .resource_spans
        .into_iter()
        .flat_map(|resource| resource.scope_spans)
        .flat_map(|scope| scope.spans)
        .next()
        .expect("the skill read's span");
    assert_eq!(span.name, "execute_tool skill code-review references/review_policy.md");
    let attribute = |key: &str| {
        span.attributes
            .iter()
            .find(|pair| pair.key == key)
            .and_then(|pair| pair.value.as_ref())
            .and_then(|value| value.value.clone())
    };
    let text = |value: &str| {
        Some(opentelemetry_proto::tonic::common::v1::any_value::Value::StringValue(
            value.to_owned(),
        ))
    };
    assert_eq!(attribute("gen_ai.skill.name"), text("code-review"));
    assert_eq!(
        attribute("gen_ai.skill.resource.name"),
        text("references/review_policy.md")
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs target/components/trogonai-otlp-exporter.wasm"]
async fn a_turn_reaches_the_collector_as_two_protobuf_posts() -> Result<(), Box<dyn std::error::Error>> {
    let collector = Collector::start(Vec::new()).await;
    let (mut exporter, _ticker) = loaded(&config(&collector)).await;

    let report = exporter.send(&turn().1).await?.expect("the export is accepted");

    assert_eq!(report.spans_sent, 3);
    assert_eq!(report.retries, 0);
    assert!(report.data_points_sent > 0);
    let received = collector.received();
    assert_eq!(received.len(), 2);
    assert!(
        received
            .iter()
            .all(|request| request.method == "POST" && request.content_type == "application/x-protobuf")
    );
    let posted = |path: &str| {
        received
            .iter()
            .find(|request| request.path == path)
            .map(|request| request.body.as_slice())
            .expect("a request to each signal's path")
    };
    assert_eq!(
        span_names(posted("/v1/traces")),
        ["chat a-model", "execute_tool read_file", "invoke_agent trogonai"]
    );
    let turn_span = ExportTraceServiceRequest::decode(posted("/v1/traces"))?
        .resource_spans
        .into_iter()
        .flat_map(|resource| resource.scope_spans)
        .flat_map(|scope| scope.spans)
        .find(|span| span.name == "invoke_agent trogonai")
        .expect("the turn's span");
    let carries = |key: &str, expected: &str| {
        turn_span.attributes.iter().any(|pair| {
            pair.key == key
                && pair.value.as_ref().and_then(|value| value.value.clone())
                    == Some(opentelemetry_proto::tonic::common::v1::any_value::Value::StringValue(
                        expected.to_owned(),
                    ))
        })
    };
    assert!(carries("gen_ai.agent.version", AGENT_VERSION));
    assert!(carries("trogonai.model_profile.id", MODEL_PROFILE));
    let metrics = ExportMetricsServiceRequest::decode(posted("/v1/metrics"))?;
    let names: Vec<String> = metrics
        .resource_metrics
        .into_iter()
        .flat_map(|resource| resource.scope_metrics)
        .flat_map(|scope| scope.metrics)
        .map(|metric| metric.name)
        .collect();
    assert!(names.contains(&"gen_ai.client.operation.duration".to_owned()));
    assert!(names.contains(&"gen_ai.client.inference.usage.input_tokens".to_owned()));
    assert!(names.contains(&"gen_ai.execute_tool.duration".to_owned()));
    Ok(())
}

#[tokio::test]
#[ignore = "needs target/components/trogonai-otlp-exporter.wasm"]
async fn an_instruction_file_reaches_the_collector_as_a_log_record_under_its_turn()
-> Result<(), Box<dyn std::error::Error>> {
    let collector = Collector::start(Vec::new()).await;
    let (mut exporter, _ticker) = loaded(&ExporterConfig {
        logs_endpoint: Some(collector.url("/v1/logs")),
        ..config(&collector)
    })
    .await;
    let (started, _) = turn();
    let rule = context_rule(&started);

    let report = exporter.send(&[rule]).await?.expect("the export is accepted");

    assert_eq!(report.log_records_sent, 1);
    let received = collector.received();
    let logs = received
        .iter()
        .find(|request| request.path == "/v1/logs")
        .expect("a logs request");
    let decoded = ExportLogsServiceRequest::decode(logs.body.as_slice())?;
    let record = &decoded.resource_logs[0].scope_logs[0].log_records[0];
    assert_eq!(record.event_name, "trogonai.context.rule");
    assert_eq!(record.span_id, started.span.context.span_id.to_bytes().to_vec());
    assert!(
        record
            .attributes
            .iter()
            .any(|pair| pair.key == "trogonai.context.rule.path")
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs target/components/trogonai-otlp-exporter.wasm"]
async fn an_overloaded_collector_is_asked_again_after_the_wait_it_names() -> Result<(), Box<dyn std::error::Error>> {
    let collector = Collector::start(vec![("/v1/traces", Answer::Status(503, "Retry-After: 0\r\n"))]).await;
    let (mut exporter, _ticker) = loaded(&config(&collector)).await;

    let report = exporter.send(&turn().1).await?.expect("accepted on the retry");

    assert_eq!(report.retries, 1);
    assert_eq!(collector.paths(), ["/v1/metrics", "/v1/traces", "/v1/traces"]);
    Ok(())
}

#[tokio::test]
#[ignore = "needs target/components/trogonai-otlp-exporter.wasm"]
async fn a_refusal_the_specification_calls_final_is_not_sent_again() -> Result<(), Box<dyn std::error::Error>> {
    let collector = Collector::start(vec![
        ("/v1/traces", Answer::Status(400, "")),
        ("/v1/metrics", Answer::Status(400, "")),
    ])
    .await;
    let (mut exporter, _ticker) = loaded(&config(&collector)).await;

    let answer = exporter.send(&turn().1).await?;

    assert!(matches!(answer, Err(ExportError::Rejected(400))), "{answer:?}");
    assert_eq!(collector.paths(), ["/v1/metrics", "/v1/traces"]);
    Ok(())
}

#[tokio::test]
#[ignore = "needs target/components/trogonai-otlp-exporter.wasm"]
async fn a_hung_traces_endpoint_does_not_keep_logs_or_metrics_from_the_collector()
-> Result<(), Box<dyn std::error::Error>> {
    let collector = Collector::start(vec![("/v1/traces", Answer::Stall)]).await;
    let (mut exporter, _ticker) = loaded(&ExporterConfig {
        logs_endpoint: Some(collector.url("/v1/logs")),
        timeout: Duration::from_secs(2),
        ..config(&collector)
    })
    .await;
    let (started, mut records) = turn();
    records.push(context_rule(&started));

    let answer = exporter.send(&records).await?;

    assert!(matches!(answer, Err(ExportError::TimedOut)), "{answer:?}");
    assert_eq!(collector.paths(), ["/v1/logs", "/v1/metrics", "/v1/traces"]);
    Ok(())
}

#[tokio::test]
#[ignore = "needs target/components/trogonai-otlp-exporter.wasm"]
async fn a_turn_still_open_at_shutdown_is_sent_as_abandoned() -> Result<(), Box<dyn std::error::Error>> {
    let collector = Collector::start(Vec::new()).await;
    let (mut exporter, _ticker) = loaded(&config(&collector)).await;
    let (started, _) = turn();
    exporter
        .send(&[TelemetryRecord::TurnStarted(started)])
        .await?
        .expect("accepted");

    let report = exporter.shutdown().await?.expect("accepted");

    assert_eq!(report.spans_sent, 1);
    let traces: Vec<Received> = collector
        .received()
        .into_iter()
        .filter(|request| request.path == "/v1/traces")
        .collect();
    assert_eq!(traces.len(), 1);
    assert_eq!(span_names(&traces[0].body), ["invoke_agent trogonai"]);
    Ok(())
}

#[tokio::test]
#[ignore = "needs target/components/trogonai-otlp-exporter.wasm"]
async fn an_endpoint_that_is_not_a_url_is_refused_before_anything_loads() -> Result<(), Box<dyn std::error::Error>> {
    let collector = Collector::start(Vec::new()).await;
    let mut broken = config(&collector);
    broken.metrics_endpoint = Some("collector.example/v1/metrics".to_owned());

    let engine = exporter_engine()?;
    let refused = OtlpExporterComponent::load(&engine, &ComponentCode::from(artifact()), &broken).await;

    assert!(refused.is_err());
    assert!(collector.received().is_empty());
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs target/components/trogonai-otlp-exporter.wasm"]
async fn the_sink_sends_what_it_buffered_when_it_shuts_down() -> Result<(), Box<dyn std::error::Error>> {
    let collector = Collector::start(Vec::new()).await;
    let export = OtlpExport::start(
        artifact(),
        config(&collector),
        Arc::new(trogonai_harness_host::Tracer::disabled()),
    )?;
    for record in turn().1 {
        export.record(record);
    }

    let shut = Arc::clone(&export);
    tokio::task::spawn_blocking(move || shut.shutdown(Duration::from_secs(10))).await?;

    let traces: Vec<Received> = collector
        .received()
        .into_iter()
        .filter(|request| request.path == "/v1/traces")
        .collect();
    assert_eq!(traces.len(), 1);
    assert_eq!(span_names(&traces[0].body).len(), 3);
    assert_eq!(export.counts().spans_sent.load(Ordering::Relaxed), 3);
    export.record(turn().1.remove(0));
    assert_eq!(export.counts().records_dropped.load(Ordering::Relaxed), 1);
    Ok(())
}
