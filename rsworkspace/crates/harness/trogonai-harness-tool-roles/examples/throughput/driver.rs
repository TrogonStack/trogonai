//! Throughput driver for #2471: N concurrent callers of one tool-role path.
//!
//! Usage: throughput key=value ...
//!   mode=call|missing|describe|admit|state   (default call)
//!   drive=spawn|join                          (default spawn)
//!   alloc=ondemand|pooling                    (default ondemand)
//!   workers=N (tokio worker threads, default = available cores)
//!   conc=N secs=S warm=S profile=out.svg reserve=BYTES (memory_reservation)
#![allow(missing_docs, clippy::print_stdout, clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use trogonai_harness_tool_roles::tool_role::{ToolRoleCall, ToolRoleState, describe, describe_and_call, load_tool_component};
use trogonai_harness_tool_roles::workspace_files::WorkspaceFileLimits;
use wasmtime::component::Component;
use wasmtime::{Config, Engine, InstanceAllocationStrategy, PoolingAllocationConfig};

fn call_of(path: &str) -> ToolRoleCall {
    ToolRoleCall {
        session: "bench-session".to_owned(),
        turn: 1,
        call: "bench-call".to_owned(),
        workspaces: vec!["main".to_owned()],
        max_input_bytes: 64 * 1024,
        max_result_bytes: 1024 * 1024,
        deadline_after: Some(Duration::from_secs(5)),
        name: "read_file".to_owned(),
        input_json: serde_json::json!({ "path": path }).to_string(),
    }
}

struct Ctx {
    engine: Engine,
    component: Component,
    root: PathBuf,
    mode: String,
}

async fn one(ctx: &Ctx) {
    match ctx.mode.as_str() {
        "state" => {
            std::hint::black_box(ToolRoleState::new(WorkspaceFileLimits::default()));
            tokio::task::yield_now().await;
        }
        "admit" => {
            let mut state = ToolRoleState::new(WorkspaceFileLimits::default());
            state.files.admit("main", &ctx.root).unwrap();
            std::hint::black_box(state);
            tokio::task::yield_now().await;
        }
        "describe" => {
            std::hint::black_box(describe(&ctx.engine, &ctx.component).await.unwrap());
        }
        mode => {
            let file = if mode == "missing" { "missing.txt" } else { "one-kib.txt" };
            let mut state = ToolRoleState::new(WorkspaceFileLimits::default());
            state.files.admit("main", &ctx.root).unwrap();
            let run = describe_and_call(&ctx.engine, &ctx.component, state, call_of(file)).await.unwrap();
            std::hint::black_box(run.outcome.unwrap());
        }
    }
}

/// Process-wide counters from /proc (no unsafe): (user s, sys s, minflt, voluntary cs, involuntary cs).
#[derive(Clone, Copy, Default)]
struct Usage {
    user: f64,
    sys: f64,
    minflt: u64,
    vcsw: u64,
    ivcsw: u64,
}

fn rusage() -> Usage {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let rest = stat.rsplit_once(')').map(|(_, r)| r).unwrap_or("");
    let f: Vec<&str> = rest.split_whitespace().collect();
    // After ")": state=0, ppid=1 ... minflt=7, utime=11, stime=12 (fields 10,14,15 in proc(5)).
    let num = |i: usize| f.get(i).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    let mut usage = Usage { user: num(11) as f64 / 100.0, sys: num(12) as f64 / 100.0, minflt: num(7), ..Usage::default() };
    if let Ok(tasks) = std::fs::read_dir("/proc/self/task") {
        for task in tasks.flatten() {
            let status = std::fs::read_to_string(task.path().join("status")).unwrap_or_default();
            for line in status.lines() {
                let value = |l: &str| l.split_whitespace().nth(1).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
                if line.starts_with("voluntary_ctxt_switches") {
                    usage.vcsw += value(line);
                } else if line.starts_with("nonvoluntary_ctxt_switches") {
                    usage.ivcsw += value(line);
                }
            }
        }
    }
    usage
}

pub fn main() {
    let args: HashMap<String, String> = std::env::args()
        .skip(1)
        .filter_map(|a| a.split_once('=').map(|(k, v)| (k.to_owned(), v.to_owned())))
        .collect();
    let get = |k: &str, d: &str| args.get(k).cloned().unwrap_or_else(|| d.to_owned());
    let conc: usize = get("conc", "1").parse().unwrap();
    let measure = Duration::from_secs_f64(get("secs", "5").parse().unwrap());
    let warm = Duration::from_secs_f64(get("warm", "1").parse().unwrap());
    let cores = std::thread::available_parallelism().unwrap().get();
    let workers: usize = get("workers", &cores.to_string()).parse().unwrap();
    let drive = get("drive", "spawn");
    let alloc = get("alloc", "ondemand");
    let mode = get("mode", "call");

    let mut config = Config::new();
    config.wasm_component_model_async(true);
    config.epoch_interruption(true);
    if let Some(r) = args.get("reserve") {
        config.memory_reservation(r.parse().unwrap());
    }
    if alloc == "pooling" {
        let mut pool = PoolingAllocationConfig::default();
        pool.total_component_instances(1000).total_core_instances(4000).total_memories(4000).total_tables(4000);
        if let Some(k) = args.get("keep") {
            let k: usize = k.parse().unwrap();
            pool.linear_memory_keep_resident(k).table_keep_resident(k).async_stack_keep_resident(k);
        }
        config.allocation_strategy(InstanceAllocationStrategy::Pooling(pool));
    }
    let engine = Engine::new(&config).unwrap();
    let artifact = args.get("wasm").map(PathBuf::from).unwrap_or_else(|| {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../target/components/trogonai-workspace-read-tool.wasm")
    });
    let component = load_tool_component(&engine, &artifact).expect("the read tool loads");
    let workspace = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("one-kib.txt"), "x".repeat(1024)).unwrap();
    let ctx = Arc::new(Ctx { engine, component, root: workspace.path().to_path_buf(), mode: mode.clone() });

    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(workers).enable_all().build().unwrap();
    let recording = Arc::new(AtomicBool::new(false));
    let stop = Arc::new(AtomicBool::new(false));

    let profiler = args.get("profile").map(|_| {
        pprof::ProfilerGuardBuilder::default()
            .frequency(997)
            .blocklist(&["libgcc", "vdso"])
            .build()
            .unwrap()
    });
    let _ = &profiler;

    // Where threads sleep in the kernel: sample /proc/self/task/*/wchan every ms while recording.
    let sampler = {
        let (recording, stop) = (recording.clone(), stop.clone());
        std::thread::spawn(move || {
            let mut counts: HashMap<String, u64> = HashMap::new();
            while !stop.load(Ordering::Relaxed) {
                if recording.load(Ordering::Relaxed) {
                    for task in std::fs::read_dir("/proc/self/task").into_iter().flatten().flatten() {
                        let comm = std::fs::read_to_string(task.path().join("comm")).unwrap_or_default();
                        if !comm.starts_with("tokio-runtime") {
                            continue;
                        }
                        let w = std::fs::read_to_string(task.path().join("wchan")).unwrap_or_default();
                        let w = if w.is_empty() || w == "0" { "running".to_owned() } else { w };
                        *counts.entry(w).or_default() += 1;
                    }
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            let total: u64 = counts.values().sum::<u64>().max(1);
            let mut v: Vec<_> = counts.into_iter().collect();
            v.sort_by(|a, b| b.1.cmp(&a.1));
            v.iter().take(6).map(|(k, c)| format!("{k}:{:.0}%", *c as f64 * 100.0 / total as f64)).collect::<Vec<_>>().join(",")
        })
    };

    let (lat, elapsed, ru0, ru1, busy, parks) = runtime.block_on(async {
        let caller = |ctx: Arc<Ctx>, recording: Arc<AtomicBool>, stop: Arc<AtomicBool>| async move {
            let mut lat = Vec::with_capacity(1 << 16);
            while !stop.load(Ordering::Relaxed) {
                let t = Instant::now();
                one(&ctx).await;
                if recording.load(Ordering::Relaxed) {
                    lat.push(t.elapsed());
                }
            }
            lat
        };
        let handle = tokio::runtime::Handle::current();
        let metrics = handle.metrics();
        let snapshot = |m: &tokio::runtime::RuntimeMetrics| {
            let n = m.num_workers();
            let busy: Duration = (0..n).map(|i| m.worker_total_busy_duration(i)).sum();
            let parks: u64 = (0..n).map(|i| m.worker_park_count(i)).sum();
            (busy, parks)
        };
        let timer = {
            let (recording, stop) = (recording.clone(), stop.clone());
            async move {
                tokio::time::sleep(warm).await;
                recording.store(true, Ordering::Relaxed);
                let start = Instant::now();
                let ru0 = rusage();
                let m0 = snapshot(&tokio::runtime::Handle::current().metrics());
                tokio::time::sleep(measure).await;
                stop.store(true, Ordering::Relaxed);
                let m1 = snapshot(&tokio::runtime::Handle::current().metrics());
                (start.elapsed(), ru0, rusage(), m1.0 - m0.0, m1.1 - m0.1)
            }
        };
        let (lat, timing) = if drive == "join" {
            let all = futures_util::stream::iter((0..conc).map(|_| caller(ctx.clone(), recording.clone(), stop.clone())))
                .buffer_unordered(conc)
                .collect::<Vec<_>>();
            let (lat, timing) = tokio::join!(all, tokio::spawn(timer));
            (lat, timing.unwrap())
        } else {
            let tasks: Vec<_> =
                (0..conc).map(|_| tokio::spawn(caller(ctx.clone(), recording.clone(), stop.clone()))).collect();
            let timing = tokio::spawn(timer).await.unwrap();
            let mut lat = Vec::new();
            for t in tasks {
                lat.push(t.await.unwrap());
            }
            (lat, timing)
        };
        let _ = metrics;
        (lat, timing.0, timing.1, timing.2, timing.3, timing.4)
    });

    let mut all: Vec<Duration> = lat.into_iter().flatten().collect();
    all.sort();
    let n = all.len();
    let q = |p: f64| all[((n as f64 * p) as usize).min(n - 1)].as_secs_f64() * 1e3;
    let wall = elapsed.as_secs_f64();
    let user = ru1.user - ru0.user;
    let sys = ru1.sys - ru0.sys;
    println!(
        "mode={mode} drive={drive} alloc={alloc} cores={cores} workers={workers} conc={conc} calls={n} rate={:.0}/s p50={:.3}ms p99={:.3}ms max={:.3}ms cpu_user={:.2} cpu_sys={:.2} cpu_per_call_us={:.1} sys_share={:.2} minflt_per_call={:.1} vcsw_per_call={:.2} ivcsw_per_call={:.2} worker_busy={:.2} parks_per_call={:.2} wchan={}",
        n as f64 / wall,
        q(0.5),
        q(0.99),
        all[n - 1].as_secs_f64() * 1e3,
        user / wall,
        sys / wall,
        (user + sys) / n as f64 * 1e6,
        sys / (user + sys),
        (ru1.minflt - ru0.minflt) as f64 / n as f64,
        (ru1.vcsw - ru0.vcsw) as f64 / n as f64,
        (ru1.ivcsw - ru0.ivcsw) as f64 / n as f64,
        busy.as_secs_f64() / wall,
        parks as f64 / n as f64,
        sampler.join().unwrap(),
    );
    if let (Some(guard), Some(path)) = (profiler, args.get("profile")) {
        let report = guard.report().build().unwrap();
        let file = std::fs::File::create(path).unwrap();
        report.flamegraph(file).unwrap();
        // Also a folded-stack text file for grepping.
        let mut folded = String::new();
        for (frames, count) in &report.data {
            let names: Vec<String> = frames
                .frames
                .iter()
                .rev()
                .map(|f| f.first().map(|s| s.name()).unwrap_or_default())
                .collect();
            folded.push_str(&format!("{} {}\n", names.join(";"), count));
        }
        std::fs::write(format!("{path}.folded"), folded).unwrap();
    }
}
