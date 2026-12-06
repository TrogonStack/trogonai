//! Allocator contention benchmark, after
//! https://dial9-rs.github.io/blog/allocator-contention-in-a-tokio-service/
//!
//! Usage: tokio-allocator-bench <mode> <threads> <payload_kb> [secs]
//!   mode = same   : N threads, each deserializes, serializes and drops locally
//!          cross  : N producers deserialize, N consumers serialize + drop (cross-thread free)
//!          tokio  : multi-thread runtime with N workers, 4N request tasks; each request
//!                   deserializes, hands the value to a consumer task over mpsc, which
//!                   serializes and drops it, then replies (latency measured end to end)
//!          local  : the tokio pipeline on N current-thread runtimes, one per thread
//!                   (thread-per-core, as Actix Web does): no cross-thread frees
//! Prints one TSV row:
//!   allocator mode threads payload_kb ops_per_s mb_per_s p50_us p99_us max_rss_mb

#[cfg(feature = "jemalloc")]
#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;
#[cfg(feature = "mimalloc")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

const ALLOCATOR: &str = if cfg!(feature = "jemalloc") {
    "jemalloc"
} else if cfg!(feature = "mimalloc") {
    "mimalloc"
} else {
    "system"
};

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use hdrhistogram::Histogram;
use serde::{Deserialize, Serialize};
use serde_json::Value;

// ---- payload: a chat session shaped like what our services move around ----

#[derive(Serialize, Deserialize)]
struct Session {
    id: String,
    model: String,
    metadata: serde_json::Map<String, Value>,
    tools: Vec<Tool>,
    messages: Vec<Message>,
}

#[derive(Serialize, Deserialize)]
struct Tool {
    name: String,
    description: String,
    input_schema: Value,
}

#[derive(Serialize, Deserialize)]
struct Message {
    id: String,
    role: String,
    content: Vec<Part>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    tool_calls: Vec<ToolCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    usage: Option<Usage>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Part {
    Text {
        text: String,
    },
    ToolResult {
        tool_call_id: String,
        output: String,
        is_error: bool,
    },
}

#[derive(Serialize, Deserialize)]
struct ToolCall {
    id: String,
    name: String,
    arguments: Value,
}

#[derive(Serialize, Deserialize)]
struct Usage {
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn range(&mut self, lo: usize, hi: usize) -> usize {
        lo + (self.next() as usize) % (hi - lo)
    }
    fn words(&mut self, n: usize) -> String {
        const W: &[&str] = &[
            "the",
            "agent",
            "reads",
            "file",
            "src/lib.rs",
            "and",
            "runs",
            "cargo",
            "test",
            "on",
            "crate",
            "with",
            "error:",
            "expected",
            "found",
            "`Option<T>`",
            "line",
            "42",
            "fn",
            "struct",
            "async",
            "await",
            "tokio",
            "spawn",
            "{",
            "}",
            "=>",
            "match",
            "Ok(())",
        ];
        let mut s = String::new();
        for i in 0..n {
            if i > 0 {
                s.push(' ');
            }
            s.push_str(W[self.range(0, W.len())]);
        }
        s
    }
}

fn schema(rng: &mut Rng) -> Value {
    let mut props = serde_json::Map::new();
    for i in 0..rng.range(2, 8) {
        props.insert(
            format!("arg_{i}"),
            serde_json::json!({"type": "string", "description": rng.words(8)}),
        );
    }
    serde_json::json!({"type": "object", "properties": props, "required": ["arg_0"]})
}

fn make_payload(target_kb: usize) -> String {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let tools = (0..20)
        .map(|i| Tool {
            name: format!("tool_{i}"),
            description: rng.words(30),
            input_schema: schema(&mut rng),
        })
        .collect();
    let mut s = Session {
        id: "sess_01HZX".into(),
        model: "qwen3-coder".into(),
        metadata: (0..10)
            .map(|i| (format!("k{i}"), Value::String(rng.words(3))))
            .collect(),
        tools,
        messages: Vec::new(),
    };
    let mut n = 0;
    while serde_json::to_string(&s).unwrap().len() < target_kb * 1024 {
        n += 1;
        let call_id = format!("call_{n}");
        s.messages.push(Message {
            id: format!("msg_{n}a"),
            role: "assistant".into(),
            content: vec![Part::Text { text: { let n = rng.range(5, 60); rng.words(n) } }],
            tool_calls: vec![ToolCall {
                id: call_id.clone(),
                name: format!("tool_{}", rng.range(0, 20)),
                arguments: serde_json::json!({"path": rng.words(1), "pattern": rng.words(2), "limit": rng.range(1, 500)}),
            }],
            usage: Some(Usage { input_tokens: rng.next() % 100_000, output_tokens: rng.next() % 4000, cache_read_tokens: rng.next() % 90_000 }),
        });
        s.messages.push(Message {
            id: format!("msg_{n}b"),
            role: "tool".into(),
            content: vec![Part::ToolResult {
                tool_call_id: call_id,
                output: {
                    let n = rng.range(10, 200);
                    rng.words(n)
                },
                is_error: rng.next().is_multiple_of(10),
            }],
            tool_calls: vec![],
            usage: None,
        });
    }
    serde_json::to_string(&s).unwrap()
}

// ---- harness ----

fn max_rss_mb() -> f64 {
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut ru) };
    // Linux: KiB, macOS: bytes.
    if cfg!(target_os = "macos") {
        ru.ru_maxrss as f64 / 1048576.0
    } else {
        ru.ru_maxrss as f64 / 1024.0
    }
}

fn hist() -> Histogram<u64> {
    Histogram::new_with_bounds(1, 60_000_000, 3).unwrap()
}

#[derive(Default)]
struct Stats {
    lat: Mutex<Option<Histogram<u64>>>,
    measuring: AtomicBool,
    stop: AtomicBool,
}

impl Stats {
    /// Each worker keeps its own histogram and merges it once at the end, so the
    /// measured loop touches no shared counter. Ops = merged sample count.
    fn merge(&self, h: &Histogram<u64>) {
        self.lat
            .lock()
            .unwrap()
            .get_or_insert_with(hist)
            .add(h)
            .unwrap();
    }
}

fn record(stats: &Stats, local: &mut Histogram<u64>, started: Instant) {
    if stats.measuring.load(Ordering::Relaxed) {
        local.saturating_record(started.elapsed().as_micros().max(1) as u64);
    }
}

fn run_same(
    payload: Arc<String>,
    threads: usize,
    stats: Arc<Stats>,
) -> Vec<std::thread::JoinHandle<()>> {
    (0..threads)
        .map(|_| {
            let (payload, stats) = (payload.clone(), stats.clone());
            std::thread::spawn(move || {
                let mut h = hist();
                while !stats.stop.load(Ordering::Relaxed) {
                    let t = Instant::now();
                    let s: Session = serde_json::from_str(&payload).unwrap();
                    let out = serde_json::to_string(&s).unwrap();
                    drop(s);
                    std::hint::black_box(out);
                    record(&stats, &mut h, t);
                }
                stats.merge(&h);
            })
        })
        .collect()
}

fn run_cross(
    payload: Arc<String>,
    threads: usize,
    stats: Arc<Stats>,
) -> Vec<std::thread::JoinHandle<()>> {
    let mut handles = Vec::new();
    let mut senders = Vec::new();
    for _ in 0..threads {
        let (tx, rx) = mpsc::sync_channel::<(Instant, Session)>(4);
        senders.push(tx);
        let stats = stats.clone();
        handles.push(std::thread::spawn(move || {
            let mut h = hist();
            while let Ok((t, s)) = rx.recv() {
                let out = serde_json::to_string(&s).unwrap();
                drop(s); // freed on a different thread than it was allocated
                std::hint::black_box(out);
                record(&stats, &mut h, t);
            }
            stats.merge(&h);
        }));
    }
    for tx in senders {
        let (payload, stats) = (payload.clone(), stats.clone());
        handles.push(std::thread::spawn(move || {
            while !stats.stop.load(Ordering::Relaxed) {
                let t = Instant::now();
                let s: Session = serde_json::from_str(&payload).unwrap();
                if tx.send((t, s)).is_err() {
                    break;
                }
            }
        }));
    }
    handles
}

fn run_tokio(
    payload: Arc<String>,
    workers: usize,
    stats: Arc<Stats>,
) -> Vec<std::thread::JoinHandle<()>> {
    vec![std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(workers)
            .build()
            .unwrap();
        rt.block_on(pipeline(payload, workers, stats));
    })]
}

/// Thread-per-core (Actix-style): one current-thread runtime per thread, the same
/// pipeline inside each, so every value is freed on the thread that allocated it.
fn run_local(
    payload: Arc<String>,
    threads: usize,
    stats: Arc<Stats>,
) -> Vec<std::thread::JoinHandle<()>> {
    (0..threads)
        .map(|_| {
            let (payload, stats) = (payload.clone(), stats.clone());
            std::thread::spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .build()
                    .unwrap();
                rt.block_on(pipeline(payload, 1, stats));
            })
        })
        .collect()
}

/// `workers` consumer tasks and 4x as many request tasks, until `stop` is set.
async fn pipeline(payload: Arc<String>, workers: usize, stats: Arc<Stats>) {
    type Job = (Session, tokio::sync::oneshot::Sender<String>);
    let mut txs = Vec::new();
    for _ in 0..workers {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Job>(4);
        txs.push(tx);
        tokio::spawn(async move {
            while let Some((s, reply)) = rx.recv().await {
                let out = serde_json::to_string(&s).unwrap();
                drop(s);
                let _ = reply.send(out);
            }
        });
    }
    let mut reqs = Vec::new();
    for i in 0..workers * 4 {
        let (payload, stats, tx) = (payload.clone(), stats.clone(), txs[i % workers].clone());
        reqs.push(tokio::spawn(async move {
            let mut h = hist();
            while !stats.stop.load(Ordering::Relaxed) {
                let t = Instant::now();
                let s: Session = serde_json::from_str(&payload).unwrap();
                let (rtx, rrx) = tokio::sync::oneshot::channel();
                if tx.send((s, rtx)).await.is_err() {
                    break;
                }
                let out = rrx.await.unwrap();
                drop(out); // response buffer freed wherever this task resumed
                record(&stats, &mut h, t);
            }
            h
        }));
    }
    for r in reqs {
        let h = r.await.unwrap();
        stats.merge(&h);
    }
}

const WARMUP: Duration = Duration::from_secs(2);

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 4 {
        eprintln!(
            "usage: {} <same|cross|tokio|local> <threads> <payload_kb> [secs]",
            args[0]
        );
        std::process::exit(2);
    }
    let mode = args[1].as_str();
    let threads: usize = args[2].parse().unwrap();
    let kb: usize = args[3].parse().unwrap();
    let secs: u64 = args.get(4).map(|s| s.parse().unwrap()).unwrap_or(10);

    let payload = Arc::new(make_payload(kb));
    let stats = Arc::new(Stats::default());

    let handles = match mode {
        "same" => run_same(payload.clone(), threads, stats.clone()),
        "cross" => run_cross(payload.clone(), threads, stats.clone()),
        "tokio" => run_tokio(payload.clone(), threads, stats.clone()),
        "local" => run_local(payload.clone(), threads, stats.clone()),
        _ => panic!("unknown mode {mode}"),
    };
    std::thread::sleep(WARMUP);
    stats.measuring.store(true, Ordering::Relaxed);
    std::thread::sleep(Duration::from_secs(secs));
    stats.measuring.store(false, Ordering::Relaxed);
    stats.stop.store(true, Ordering::Relaxed);
    for h in handles {
        h.join().unwrap();
    }

    let lat = stats.lat.lock().unwrap().take().unwrap_or_else(hist);
    let ops = lat.len() as f64 / secs as f64;
    println!(
        "{ALLOCATOR}\t{mode}\t{threads}\t{kb}\t{ops:.1}\t{:.1}\t{}\t{}\t{:.0}",
        ops * payload.len() as f64 / 1e6,
        lat.value_at_quantile(0.5),
        lat.value_at_quantile(0.99),
        max_rss_mb()
    );
}
