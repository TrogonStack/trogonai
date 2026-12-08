#!/usr/bin/env python3
"""Concurrent cold `cargo build`s, with and without host-budget. Linux only (reads /proc).

Scenarios:
- batch: N cold builds start at once, the way N agent sessions in N worktrees do.
- quick: B cold builds start at once; after a delay one agent rebuilds a single edited
  crate in a warm checkout. The question is how long that quick job takes.
- mixed: B cold builds start at once while A agents each loop edit-and-rebuild in their
  own warm checkout (touch, build one crate, pause) until the cold builds finish. The
  question is the small-job latency over the whole run and what it costs the big builds.

Arms: no daemon; reserved CPU slots only; slots for big builds plus a small jobserver
pool for small work (the default, 2/4/8 tokens); one host jobserver for everything; the
default lanes reached through the shim, which sizes each plain `cargo build` by its kind
instead of the benchmark's --cpu/--mem-mb. Peak RSS and the peak number of running rustc processes are sampled
every 0.2 s over the benchmark's own process tree plus the daemon's lease scopes
(cgroup isolation runs commands outside this process tree).
"""
import argparse, glob, json, os, shutil, subprocess, tempfile, threading, time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

HERE = Path(__file__).resolve().parent
FIXTURE = HERE / "fixture"
PAGE = os.sysconf("SC_PAGE_SIZE")


def process_table():
    table = {}
    for d in os.listdir("/proc"):
        if not d.isdigit():
            continue
        try:
            with open(f"/proc/{d}/stat") as f:
                head, tail = f.read().rsplit(")", 1)
        except OSError:
            continue
        # After the command name: state ppid ... rss is field 24 overall, index 21 here.
        fields = tail.split()
        table[int(d)] = (int(fields[1]), head.split("(", 1)[1], int(fields[21]) * PAGE)
    return table


def lease_scope_pids():
    pids = set()
    for procs in glob.glob(f"/sys/fs/cgroup/user.slice/user-{os.getuid()}.slice/"
                           f"user@{os.getuid()}.service/app.slice/host-budget-*.scope/cgroup.procs"):
        try:
            pids.update(int(p) for p in Path(procs).read_text().split())
        except OSError:
            pass
    return pids


def sample(root_pid):
    """(RSS MiB, running rustc) over root_pid's tree and every lease scope."""
    table = process_table()
    kids = {}
    for pid, (ppid, _, _) in table.items():
        kids.setdefault(ppid, []).append(pid)
    seen, stack = set(), [root_pid, *lease_scope_pids()]
    while stack:
        p = stack.pop()
        if p in seen:
            continue
        seen.add(p)
        stack.extend(kids.get(p, []))
    rss = sum(table[p][2] for p in seen if p in table)
    rustc = sum(1 for p in seen if p in table and table[p][1] == "rustc")
    return rss / 2**20, rustc


def mem_available_mb():
    with open("/proc/meminfo") as f:
        for line in f:
            if line.startswith("MemAvailable:"):
                return int(line.split()[1]) / 1024


def timed(argv, cwd, env, start):
    """Runs one command; returns (start offset, end offset) from the batch start."""
    t0 = time.monotonic() - start
    subprocess.run(argv, cwd=cwd, env=env, check=True)
    return t0, time.monotonic() - start


def measure_builds(commands):
    """Each waiter timestamps its own child as soon as it exits."""
    with ThreadPoolExecutor(max_workers=len(commands)) as pool:
        start = time.monotonic()
        futures = [pool.submit(lambda c: timed(*c, start)[1], c) for c in commands]
        return [f.result() for f in futures]


def cargo_env():
    env = dict(os.environ, MBX_DISABLE="1", RUSTC_WRAPPER="", CARGO_INCREMENTAL="0")
    for k in ("CARGO_TARGET_DIR", "CARGO_MAKEFLAGS", "MAKEFLAGS", "MFLAGS"):
        env.pop(k, None)
    return env


def wrap(args, arm, sock, argv, cpu, mem_mb, label):
    if arm.get("shim"):
        # The shim directory first on PATH, as an agent session has it; no sizes given.
        env = cargo_env()
        return argv, dict(env, PATH=f"{sock.parent / 'shims'}:{env['PATH']}", HOSTBUDGET_SOCKET=str(sock))
    if arm["serve"] is None:
        return argv, dict(cargo_env(), CARGO_BUILD_JOBS=str(cpu))
    return ([args.bin, "--socket", str(sock), "run", "--cpu", str(cpu), "--mem-mb", str(mem_mb),
             "--label", label, "--"] + argv, cargo_env())


def run_arm(args, arm, work, quick_srcs):
    sock = work / "hb.sock"
    if arm.get("shim"):
        (work / "shims").mkdir()
        (work / "shims" / "cargo").symlink_to(args.bin)
    builds = []
    for i in range(args.builds):
        src = work / f"wt{i}"
        shutil.copytree(FIXTURE, src)
        argv = ["cargo", "build", "--locked", "--quiet", "--target-dir", str(work / f"out{i}")]
        cmd, env = wrap(args, arm, sock, argv, args.jobs, args.mem_mb, f"build{i}")
        builds.append((cmd, src, env))
    daemon = None
    if arm["serve"] is not None:
        daemon = subprocess.Popen(
            [args.bin, "--socket", str(sock), "serve", "--cpu", str(args.host_cpu),
             "--reserve-mb", "2048", "--log", str(work / "leases.jsonl"), "--tick-ms", "200",
             *arm["serve"]])
        deadline = time.monotonic() + 10
        while not sock.exists():
            if daemon.poll() is not None:
                raise RuntimeError(f"daemon exited during startup: {daemon.returncode}")
            if time.monotonic() >= deadline:
                daemon.kill()
                raise TimeoutError("daemon startup timed out")
            time.sleep(0.05)

    peak = {"rss": 0.0, "rustc": 0, "min_avail": float("inf")}
    stop = threading.Event()

    def sampler():
        me = os.getpid()
        while not stop.is_set():
            rss, rustc = sample(me)
            peak["rss"] = max(peak["rss"], rss)
            peak["rustc"] = max(peak["rustc"], rustc)
            peak["min_avail"] = min(peak["min_avail"], mem_available_mb())
            time.sleep(0.2)

    thread = threading.Thread(target=sampler, daemon=True)
    thread.start()
    quick = None
    small = []
    try:
        if args.scenario == "batch":
            done = measure_builds(builds)
        elif args.scenario == "mixed":
            done = mixed(args, arm, sock, builds, quick_srcs, small)
        else:
            quick_src = quick_srcs[0]
            (quick_src / "src" / "main.rs").touch()
            argv = ["cargo", "build", "--locked", "--quiet", "--target-dir", str(quick_src / "out")]
            qcmd, qenv = wrap(args, arm, sock, argv, args.quick_cpu, 1000, "quick")
            with ThreadPoolExecutor(max_workers=len(builds) + 1) as pool:
                start = time.monotonic()
                futures = [pool.submit(timed, *b, start) for b in builds]
                time.sleep(args.quick_delay)
                qf = pool.submit(timed, qcmd, quick_src, qenv, start)
                done = [f.result()[1] for f in futures]
                q0, q1 = qf.result()
                quick = round(q1 - q0, 1)
    finally:
        stop.set()
        thread.join()
        if daemon:
            daemon.terminate()
            daemon.wait()
    waits = []
    kinds = {}
    if daemon:
        for line in (work / "leases.jsonl").read_text().splitlines():
            entry = json.loads(line)
            waits.append(round(entry["granted_at"] - entry["queued_at"], 1))
            # The shim starts each label with the kind it picked; count each size it gave.
            if arm.get("shim"):
                size = f"{entry['label'].split()[0]} {entry['cpu']}cpu/{entry['mem_mb']}MB"
                kinds[size] = kinds.get(size, 0) + 1
        expected = len(builds) + (args.scenario == "quick") + len(small)
        # A managed arm whose commands never reached the daemon would measure nothing.
        assert len(waits) == expected, f"{arm['name']}: {len(waits)} leases, expected {expected}"
    done.sort()
    result = {
        "arm": arm["name"],
        "makespan_s": round(max(done), 1),
        "mean_completion_s": round(sum(done) / len(done), 1),
        "first_done_s": round(done[0], 1),
        "build_end_s": [round(x, 1) for x in done],
        "queue_wait_s": sorted(waits),
        "peak_tree_rss_mb": round(peak["rss"]),
        "peak_rustc": peak["rustc"],
        "min_mem_available_mb": round(peak["min_avail"]),
    }
    if kinds:
        result["lease_sizes"] = kinds
    if quick is not None:
        result["quick_s"] = quick
    if small:
        lat = sorted(small)
        result.update(small_jobs=len(lat), small_p50_s=round(lat[len(lat) // 2], 1),
                      small_p90_s=round(lat[int(len(lat) * 0.9)], 1), small_max_s=round(lat[-1], 1))
    return result


def mixed(args, arm, sock, builds, quick_srcs, small):
    """Cold builds plus agent loops; appends each small job's latency to `small`."""
    finished = threading.Event()
    lock = threading.Lock()

    def agent(k, src):
        argv = ["cargo", "build", "--locked", "--quiet", "--target-dir", str(src / "out")]
        cmd, env = wrap(args, arm, sock, argv, args.quick_cpu, 1000, f"agent{k}")
        while not finished.is_set():
            (src / "src" / "main.rs").touch()
            t0 = time.monotonic()
            subprocess.run(cmd, cwd=src, env=env, check=True)
            with lock:
                small.append(time.monotonic() - t0)
            finished.wait(args.agent_gap)

    with ThreadPoolExecutor(max_workers=len(builds) + len(quick_srcs)) as pool:
        start = time.monotonic()
        futures = [pool.submit(timed, *b, start) for b in builds]
        agents = [pool.submit(agent, k, src) for k, src in enumerate(quick_srcs)]
        try:
            done = [f.result()[1] for f in futures]
        finally:
            # A failed cold build must stop the agents too, or the executor waits on them forever.
            finished.set()
        for a in agents:
            a.result()
    return done


ARMS = {
    "free": {"name": "free-for-all", "serve": None},
    "slots": {"name": "slots fifo", "serve": ["--lane", "all=slots"]},
    "split": {"name": "slots + small pool 4", "serve": []},  # the daemon's default lanes
    "split2": {"name": "slots + small pool 2", "serve": ["--lane", "big=slots,min-cpu=4", "--lane", "small=pool:2"]},
    "split8": {"name": "slots + small pool 8", "serve": ["--lane", "big=slots,min-cpu=4", "--lane", "small=pool:8"]},
    "jobserver": {"name": "jobserver", "serve": ["--lane", "all=pool"]},
    "shim": {"name": "shim, kind defaults", "serve": [], "shim": True},
}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", required=True)
    ap.add_argument("--scenario", choices=["batch", "quick", "mixed"], default="batch")
    ap.add_argument("--builds", type=int, default=4)
    ap.add_argument("--jobs", type=int, default=8, help="CPU each build asks for")
    ap.add_argument("--mem-mb", type=int, default=3000, help="memory each managed build declares")
    ap.add_argument("--host-cpu", type=int, default=16, help="daemon CPU slots or jobserver tokens")
    ap.add_argument("--quick-cpu", type=int, default=2)
    ap.add_argument("--quick-delay", type=float, default=3.0)
    ap.add_argument("--agents", type=int, default=3, help="mixed: agent edit loops")
    ap.add_argument("--agent-gap", type=float, default=2.0, help="mixed: pause between edits")
    ap.add_argument("--arms", nargs="+", choices=list(ARMS), default=list(ARMS))
    ap.add_argument("--repeat", type=int, default=1)
    ap.add_argument("--out", required=True)
    # Not /tmp: on many Linux hosts it is tmpfs, and target dirs there would count as memory.
    ap.add_argument("--work-root", default=str(Path.home() / ".cache" / "hb-bench"))
    args = ap.parse_args()
    args.bin = str(Path(args.bin).resolve())

    subprocess.run(["cargo", "fetch", "--locked", "--quiet"], cwd=FIXTURE, check=True)
    Path(args.work_root).mkdir(parents=True, exist_ok=True)
    quick_srcs = []
    # Warm checkouts, built once untimed; each arm touches one file and rebuilds.
    for _ in range({"quick": 1, "mixed": args.agents}.get(args.scenario, 0)):
        src = Path(tempfile.mkdtemp(prefix="quick-", dir=args.work_root))
        shutil.copytree(FIXTURE, src, dirs_exist_ok=True)
        subprocess.run(["cargo", "build", "--locked", "--quiet", "--target-dir",
                        str(src / "out")], cwd=src, env=cargo_env(), check=True)
        quick_srcs.append(src)
    arms = [ARMS[a] for a in args.arms]
    load_before = os.getloadavg()
    results = []
    try:
        for rep in range(args.repeat):
            for arm in (arms if rep % 2 == 0 else arms[::-1]):
                work = Path(tempfile.mkdtemp(prefix="run-", dir=args.work_root))
                load = [round(x, 1) for x in os.getloadavg()]
                try:
                    r = run_arm(args, arm, work, quick_srcs)
                finally:
                    shutil.rmtree(work, ignore_errors=True)
                r["rep"] = rep
                r["load_before"] = load
                print(json.dumps(r), flush=True)
                results.append(r)
    finally:
        for src in quick_srcs:
            shutil.rmtree(src, ignore_errors=True)
    meta = {k: getattr(args, k) for k in
            ("scenario", "builds", "jobs", "mem_mb", "host_cpu", "quick_cpu", "quick_delay",
             "agents", "agent_gap")}
    meta.update(nproc=os.cpu_count(), load_before=load_before)
    Path(args.out).write_text(json.dumps({"meta": meta, "results": results}, indent=2))


if __name__ == "__main__":
    main()
