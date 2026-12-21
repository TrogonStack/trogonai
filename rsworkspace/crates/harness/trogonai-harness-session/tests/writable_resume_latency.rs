//! Manual writable-resume latency probe.
#![allow(clippy::expect_used)]

use std::fs::{self, File};
use std::hint::black_box;
use std::io::{BufReader, BufWriter, Read, Seek, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures_executor::block_on;
use trogonai_harness_host::Environment as _;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, FixedTimer};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Clock, LeafName, Timer};
use trogonai_harness_host_native::ProcessEnvironment;
use trogonai_harness_host_native::open_private_dir;
use trogonai_harness_session::conversation_event::{
    ArtifactCompleteness, ConversationAssistant, ConversationEnvelope, ConversationEvent, ConversationToolCall,
    ConversationToolResult, ConversationTurnCompleted, ConversationUser, FinalToolIdentity, ToolExecutionProvenance,
    decode_conversation_envelope, encode_conversation_frame,
};
use trogonai_harness_session::conversation_frame::CONVERSATION_SCHEMA_VERSION;
use trogonai_harness_session::conversation_replay::{find_conversation_replay_window, replay_conversation_history};
use trogonai_harness_session::conversation_writer::ConversationWriter;
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_session::log::Options;
use trogonai_harness_session::log_markers::{EVENTS_FILE, MANIFEST_FILE, OpenMode};
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::session_metadata::{SessionMetadata, encode_session_metadata};
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_types::chat::{ArgumentIntegrity, ProviderReplay};
use trogonai_harness_types::persisted_result::PersistedToolStatus;
use trogonai_harness_types::provider::ProviderSelection;
use trogonai_harness_types::{ModelId, ProviderId, SessionId, UnixMillis};

const COMPLETE_RESULT_BYTES: usize = 16 * 1024;
const PARTIAL_RESULT_BYTES: usize = 64 * 1024;
const PREVIEW_BYTES: usize = 4 * 1024;

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Harness {
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    entropy: FixedEntropy,
    cancel: CancelToken,
    tracer: Arc<Tracer>,
}

impl Harness {
    fn new() -> Self {
        let clock = FixedClock::new();
        Self {
            timer: Arc::new(FixedTimer::on(clock.clone())),
            clock: Arc::new(clock),
            entropy: FixedEntropy::repeating([7]),
            cancel: CancelToken::new(),
            tracer: Arc::new(Tracer::disabled()),
        }
    }

    fn host(&self) -> SessionHost<'_> {
        SessionHost {
            clock: &self.clock,
            timer: self.timer.as_ref(),
            entropy: &self.entropy,
            cancel: &self.cancel,
            tracer: &self.tracer,
        }
    }
}

#[derive(Debug)]
struct Generated {
    id: SessionId,
    session_dir: PathBuf,
    event_bytes: u64,
    artifact_bytes: u64,
    turns: usize,
    events: u64,
    complete_results: usize,
    partial_results: usize,
}

fn frame(seq: u64, event: ConversationEvent) -> String {
    encode_conversation_frame(&ConversationEnvelope {
        compatibility_usage_totals: None,
        schema_version: CONVERSATION_SCHEMA_VERSION,
        seq,
        timestamp_ms: 1,
        event,
    })
    .expect("valid synthetic conversation frame")
}

fn replay(payload: &str) -> ProviderReplay {
    ProviderReplay {
        source: ProviderSelection {
            provider: ProviderId::Gateway,
            model: ModelId::new("benchmark/model").expect("model"),
        },
        parts_json: format!(r#"[{{"type":"reasoning","text":"{payload}"}}]"#),
    }
}

fn generate_session(home: &Path, target_mb: usize) -> Generated {
    let id = SessionId::new(format!("resume-bench-{target_mb}mb")).expect("session id");
    let session_dir = home.join(".trogonai-agent/sessions").join(id.as_str());
    let result_dir = session_dir.join("tool-results");
    fs::create_dir_all(&result_dir).expect("session directories");
    fs::set_permissions(&session_dir, fs::Permissions::from_mode(0o700)).expect("session mode");
    fs::set_permissions(&result_dir, fs::Permissions::from_mode(0o700)).expect("result mode");

    let workspace = WorkspaceRoot::new("/projects/trogonai-benchmark").expect("workspace");
    let metadata = SessionMetadata::new(
        id.clone(),
        workspace.clone(),
        workspace,
        UnixMillis::new(1),
        ModelId::new("benchmark/model").expect("model"),
    );
    fs::write(
        session_dir.join(MANIFEST_FILE),
        encode_session_metadata(&metadata).expect("metadata"),
    )
    .expect("write metadata");
    fs::set_permissions(session_dir.join(MANIFEST_FILE), fs::Permissions::from_mode(0o600)).expect("metadata mode");

    let complete_template = session_dir.join("complete-template");
    let partial_template = session_dir.join("partial-template");
    fs::write(&complete_template, vec![b'c'; COMPLETE_RESULT_BYTES]).expect("complete template");
    fs::write(&partial_template, vec![b'p'; PARTIAL_RESULT_BYTES]).expect("partial template");
    fs::set_permissions(&complete_template, fs::Permissions::from_mode(0o600)).expect("complete template mode");
    fs::set_permissions(&partial_template, fs::Permissions::from_mode(0o600)).expect("partial template mode");

    let target = target_mb * 1024 * 1024;
    let event_file = File::create(session_dir.join(EVENTS_FILE)).expect("event file");
    let mut writer = BufWriter::with_capacity(1024 * 1024, event_file);
    let provider_payload = "r".repeat(8 * 1024);
    let assistant_text = "Analysis and implementation detail. ".repeat(40);
    let arguments = format!(r#"{{"path":"/project/src/lib.rs","query":"{}"}}"#, "q".repeat(768));
    let preview = "tool output line\n".repeat(PREVIEW_BYTES / 17);
    let mut seq = 0u64;
    let mut turns = 0usize;
    let mut artifact_bytes = 0u64;
    let mut complete_results = 0usize;
    let mut partial_results = 0usize;

    while writer.stream_position().expect("position") < target as u64 {
        let call_id = format!("call-{turns}");
        let artifact = format!("result-command-{turns}.txt");
        let complete = turns.is_multiple_of(5);
        let template = if complete {
            complete_results += 1;
            artifact_bytes += COMPLETE_RESULT_BYTES as u64;
            &complete_template
        } else {
            partial_results += 1;
            artifact_bytes += PARTIAL_RESULT_BYTES as u64;
            &partial_template
        };
        fs::hard_link(template, result_dir.join(&artifact)).expect("artifact link");

        let events = [
            ConversationEvent::User(ConversationUser {
                text: format!(
                    "Investigate the production issue in module {turns}; preserve behavior and verify the result."
                ),
                images: Vec::new(),
                work_id: None,
                message_id: None,
                operations: Vec::new(),
            }),
            ConversationEvent::Assistant(ConversationAssistant {
                text: assistant_text.clone(),
                provider_replay: (!(turns + 1).is_multiple_of(3)).then(|| replay(&provider_payload)),
                standalone_response: false,
            }),
            ConversationEvent::ToolCall(ConversationToolCall {
                call_id: call_id.clone(),
                tool_name: "read_file".to_owned(),
                arguments_json: arguments.clone(),
                argument_integrity: ArgumentIntegrity::Valid,
                provisional_id: None,
                issued_as: None,
                provider_result: None,
                final_identity: FinalToolIdentity::Valid,
                provenance: ToolExecutionProvenance::TrogonaiLocal,
            }),
            ConversationEvent::ToolResult(Box::new(ConversationToolResult {
                call_id,
                tool_name: "read_file".to_owned(),
                status: PersistedToolStatus::Success,
                artifact_ref: artifact,
                tool_image_handle: None,
                output_fragments: Vec::new(),
                output_bytes: Some(if complete {
                    COMPLETE_RESULT_BYTES as u64
                } else {
                    PARTIAL_RESULT_BYTES as u64
                }),
                stored_bytes: if complete {
                    COMPLETE_RESULT_BYTES as u64
                } else {
                    PARTIAL_RESULT_BYTES as u64
                },
                completeness: if complete {
                    ArtifactCompleteness::Complete
                } else {
                    ArtifactCompleteness::Partial
                },
                preview: Some(preview.clone()),
                provider_native: false,
                review_feedback: false,
                created_at_ms: 1,
                permission_feedback: Vec::new(),
                committed_file_presentation: None,
                command_replay_ref: None,
                command_replay_bytes: None,
                command_process_presentation: None,
                terminal_action_presentation: None,
            })),
            ConversationEvent::Assistant(ConversationAssistant {
                text: format!("The file evidence for turn {turns} has been reviewed."),
                provider_replay: None,
                standalone_response: false,
            }),
            ConversationEvent::TurnCompleted(ConversationTurnCompleted {
                definition: None,
                files: Vec::new(),
                turn_summary: None,
            }),
        ];
        for event in events {
            seq += 1;
            writer.write_all(frame(seq, event).as_bytes()).expect("frame");
        }
        turns += 1;
    }
    writer.flush().expect("flush events");
    drop(writer);
    fs::set_permissions(session_dir.join(EVENTS_FILE), fs::Permissions::from_mode(0o600)).expect("events mode");
    fs::remove_file(complete_template).expect("remove template");
    fs::remove_file(partial_template).expect("remove template");
    let event_bytes = fs::metadata(session_dir.join(EVENTS_FILE))
        .expect("event metadata")
        .len();
    Generated {
        id,
        session_dir,
        event_bytes,
        artifact_bytes,
        turns,
        events: seq,
        complete_results,
        partial_results,
    }
}

fn pollute_cache(path: &Path, bytes: usize) {
    if !path.exists() {
        let mut writer = BufWriter::with_capacity(1024 * 1024, File::create(path).expect("polluter"));
        let block = vec![0x5au8; 1024 * 1024];
        for _ in 0..bytes / block.len() {
            writer.write_all(&block).expect("polluter write");
        }
        writer.flush().expect("polluter flush");
    }
    let mut reader = BufReader::with_capacity(1024 * 1024, File::open(path).expect("polluter"));
    let mut block = vec![0u8; 1024 * 1024];
    let mut checksum = 0u64;
    loop {
        let read = reader.read(&mut block).expect("polluter read");
        if read == 0 {
            break;
        }
        checksum = checksum.wrapping_add(u64::from(block[read - 1]));
    }
    black_box(checksum);
}

fn millis(values: &[Duration]) -> String {
    values
        .iter()
        .map(|value| format!("{:.3}", value.as_secs_f64() * 1000.0))
        .collect::<Vec<_>>()
        .join(",")
}

#[test]
#[ignore = "manual latency benchmark; run with --release --ignored --nocapture"]
fn writable_resume_latency_manual() {
    let sizes = ProcessEnvironment
        .var("TROGONAI_AGENT_SESSION_BENCH_SIZES_MB")
        .unwrap_or_else(|| "10,50,100".to_owned())
        .split(',')
        .map(|value| value.parse::<usize>().expect("integer megabytes"))
        .collect::<Vec<_>>();
    let pollution_mb = ProcessEnvironment
        .var("TROGONAI_AGENT_SESSION_BENCH_POLLUTION_MB")
        .map_or(256, |value| value.parse::<usize>().expect("pollution MB"));
    let iterations = ProcessEnvironment
        .var("TROGONAI_AGENT_SESSION_BENCH_ITERATIONS")
        .map_or(3, |value| value.parse::<usize>().expect("iterations"));
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH).expect("time").as_nanos();
    let scratch =
        Scratch(std::env::temp_dir().join(format!("trogonai-session-resume-bench-{}-{nonce}", std::process::id())));
    fs::create_dir_all(scratch.0.join(".trogonai-agent/sessions")).expect("scratch");
    fs::set_permissions(&scratch.0, fs::Permissions::from_mode(0o700)).expect("home mode");
    fs::set_permissions(scratch.0.join(".trogonai-agent"), fs::Permissions::from_mode(0o700)).expect("profile mode");
    fs::set_permissions(
        scratch.0.join(".trogonai-agent/sessions"),
        fs::Permissions::from_mode(0o700),
    )
    .expect("sessions mode");
    let polluter = scratch.0.join("cache-pollution.bin");
    let home_handle = open_private_dir(&scratch.0).expect("open scratch");
    let root = block_on(SessionsRoot::from_home(
        home_handle.as_ref(),
        &scratch.0,
        OpenMode::Writable,
    ))
    .expect("sessions root");
    let harness = Harness::new();

    println!("config sizes_mb={sizes:?} iterations={iterations} pollution_mb={pollution_mb}");
    for target_mb in sizes {
        let generated = generate_session(&scratch.0, target_mb);
        let event_path = generated.session_dir.join(EVENTS_FILE);

        let read_started = Instant::now();
        let bytes = fs::read(&event_path).expect("read events");
        let read_once = read_started.elapsed();
        let utf8_started = Instant::now();
        let text = String::from_utf8(bytes).expect("utf-8 events");
        let utf8 = utf8_started.elapsed();
        let scan_started = Instant::now();
        let window = find_conversation_replay_window(&text, generated.event_bytes).expect("scan window");
        let scan = scan_started.elapsed();
        let replay_started = Instant::now();
        let (history, replay_seq, _) =
            replay_conversation_history(&text, generated.event_bytes, Some(window)).expect("history replay");
        let replay = replay_started.elapsed();
        assert_eq!(history.len(), generated.turns);
        assert_eq!(replay_seq, generated.events);
        black_box(history);

        let mut decode_count = 0u64;
        let decode_started = Instant::now();
        for line in text.split_inclusive('\n') {
            black_box(decode_conversation_envelope(line).expect("decode"));
            decode_count += 1;
        }
        let decode = decode_started.elapsed();
        assert_eq!(decode_count, generated.events);

        let session_handle = open_private_dir(&generated.session_dir).expect("session handle");
        let events_leaf = LeafName::new(EVENTS_FILE).expect("events leaf");
        let writer_file = block_on(session_handle.open_existing_child_file(&events_leaf))
            .expect("writer file")
            .expect("events exist");
        let writer_started = Instant::now();
        let writer = block_on(ConversationWriter::open(writer_file)).expect("writer opens");
        let writer_open = writer_started.elapsed();
        assert_eq!(writer.last_seq(), generated.events);
        drop(writer);

        let mut raw_three = Vec::new();
        for _ in 0..iterations {
            pollute_cache(&polluter, pollution_mb * 1024 * 1024);
            let started = Instant::now();
            for _ in 0..3 {
                black_box(fs::read(&event_path).expect("raw read"));
            }
            raw_three.push(started.elapsed());
        }

        let mut production = Vec::new();
        for _ in 0..iterations {
            pollute_cache(&polluter, pollution_mb * 1024 * 1024);
            let started = Instant::now();
            let resumed =
                block_on(root.resume_conversation_for_write(&generated.id, &Options::default(), &harness.host()))
                    .expect("production writable resume");
            production.push(started.elapsed());
            assert_eq!(resumed.state().history.turns().len(), generated.turns);
            drop(resumed);
        }

        println!(
            "result target_mb={target_mb} event_bytes={} artifact_logical_bytes={} turns={} events={} complete_results={} partial_results={} read_once_ms={:.3} utf8_ms={:.3} scan_ms={:.3} replay_ms={:.3} decode_only_ms={:.3} writer_open_ms={:.3} raw_three_coldish_ms=[{}] production_coldish_ms=[{}]",
            generated.event_bytes,
            generated.artifact_bytes,
            generated.turns,
            generated.events,
            generated.complete_results,
            generated.partial_results,
            read_once.as_secs_f64() * 1000.0,
            utf8.as_secs_f64() * 1000.0,
            scan.as_secs_f64() * 1000.0,
            replay.as_secs_f64() * 1000.0,
            decode.as_secs_f64() * 1000.0,
            writer_open.as_secs_f64() * 1000.0,
            millis(&raw_three),
            millis(&production),
        );
    }
}
