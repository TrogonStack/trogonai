import assert from "node:assert/strict";
import { fork } from "node:child_process";
import { randomUUID } from "node:crypto";
import { once } from "node:events";
import { setTimeout as delay } from "node:timers/promises";
import type { Client } from "@durable-nats/sdk";
import type { Connection } from "../actor-demo.ts";
import { artifacts } from "./project.ts";
import {
  assignment, checkpoint, jobs, protectedAttempt, receipt, report, role, runLimitMs, tasks,
  type FactoryEvent, type Notice, type Settings, type Task,
} from "./protocol.ts";
import { cleanupBox, cleanupVolume, hostId, startBox, type Placement } from "./sandbox.ts";

export interface Controls {
  signal: AbortSignal;
  paused: boolean;
  crashes: Set<Task>;
  interactive: boolean;
  automatic: boolean;
}

export interface Run {
  runId: string;
  connection: Connection;
  controls: Controls;
  history: { record(notice: Notice): void; events: FactoryEvent[] };
  mode: Settings["mode"];
  storage: Placement["storage"];
  from?: string | undefined;
  to?: string | undefined;
}

export function scriptedCrash(event: Notice) {
  if (event.task === "coordinator") {
    return event.invocationId === "start" && ((event.kind === "planned" && event.attempt === 1) ||
      (event.kind === "dispatched" && event.attempt === 2));
  }
  return event.kind === "published" && event.attempt === 1 && (event.task === "build" || event.task === "test");
}

const boundaries = new Set(["claimed", "planned", "dispatched", "sandbox", "generated", "published", "restored"]);
const resource = () => "factory-" + randomUUID();

async function attempt(config: Settings, signal: AbortSignal, onEvent: (event: Notice) => Promise<boolean>) {
  signal.throwIfAborted();
  const child = fork(new URL("./worker.ts", import.meta.url), [], { execArgv: [], silent: true });
  const exited = once(child, "exit");
  const stop = () => { child.kill("SIGKILL"); };
  // On quit, let a pending Docker create finish before the parent checks for
  // leftovers. Injected crashes only occur when a child is waiting for IPC.
  const cancel = () => { child.kill("SIGTERM"); };
  signal.addEventListener("abort", cancel, { once: true });
  child.stdout?.resume();
  child.stderr?.resume();
  let interrupted: Notice | undefined;
  let failed: unknown;
  let done = false;
  const message = async (raw: unknown) => {
    try {
      const notice = checkpoint.parse(raw);
      if (await onEvent(notice)) {
        interrupted = notice;
        stop();
      } else {
        done = notice.kind === "completed";
        if (child.connected) child.send("continue");
      }
    } catch (error) {
      failed = error;
      stop();
    }
  };
  child.on("message", message);
  try {
    child.send(config);
    const [code, reason] = await exited;
    signal.throwIfAborted();
    if (failed) throw failed;
    if (interrupted && reason === "SIGKILL") return interrupted;
    if (code !== 0 || !done) throw new Error(config.task + " worker exited before settlement");
    return undefined;
  } finally {
    child.off("message", message);
    signal.removeEventListener("abort", cancel);
    if (config.task !== "coordinator") await cleanupBox(config.placement);
  }
}

async function prove(client: Client, run: Run) {
  const key = run.runId;
  const { events, record } = run.history;
  const reports = [];
  const inboxes = [];
  const store = artifacts(client, key);
  for (const task of tasks) {
    const actor = client.actor(role(task), key);
    const { entries, nextSequence } = await actor.inspect();
    assert.equal(nextSequence, undefined);
    inboxes.push({ task, entries });
    const expected = task === "coordinator" ? ["start", ...jobs.map(job => report(key, job))] : [assignment(key, task)];
    assert.deepEqual(entries.map(e => e.invocationId).sort(), expected.sort(), "Missing or duplicate inbox entry");
    assert(entries.every(e => e.status === "succeeded" && e.attempt === e.leaseExpirations + 1));
    for (const entry of entries) {
      const trace = events.filter(e => e.task === task && e.invocationId === entry.invocationId);
      assert.equal(trace.filter(e => e.kind === "interrupted").length, entry.leaseExpirations);
      assert.equal(trace.filter(e => e.kind === "claimed").length, entry.attempt);
      assert.equal(entry.checkpointIndex, task === "coordinator" ? 1 : 2);
    }
    if (task === "coordinator") continue;
    const delivery = await actor.get(assignment(key, task));
    const result = receipt.parse(delivery.result);
    assert.equal(result.job, task);
    assert.deepEqual((await client.actor(role("coordinator"), key).get(report(key, task))).input, result);
    await store.read(result);
    reports.push(result);
    const calls = events.filter(e => e.task === task && e.kind === "published");
    assert(calls.length && calls.every(e => e.digest === result.digest), "Unconfirmed artifact receipt");
    assert.equal(events.filter(e => e.task === task && e.kind === "generated").length, 1);
    record({ task, attempt: delivery.attempt, kind: "verified", invocationId: delivery.invocationId, digest: result.digest,
      detail: "1 assignment, " + calls.length + " publication " + (calls.length === 1 ? "request" : "requests") +
        ", 1 write, 1 report" });
  }
  return { files: await store.assemble(reports), inboxes };
}

export async function runFactory(client: Client, run: Run) {
  const { controls, connection, history, mode, storage } = run;
  assert.equal(client.origin, connection.group, "Workers and supervisor need the same origin");
  const first = await hostId(run.from);
  const replacement = run.to ? await hostId(run.to) : first;
  if (run.to) assert.notEqual(first, replacement, "Choose two different Docker daemons for cross-host recovery");
  const stop = new AbortController();
  const signal = AbortSignal.any([controls.signal, stop.signal, AbortSignal.timeout(runLimitMs)]);
  const gates = new Map(tasks.map(task => [task, new AbortController()]));
  const injected = new Set<string>();
  const submit = () => client.actor(role("coordinator"), run.runId)
    .submit("start", null, { invocationId: "start", maxAttempts: 5 });
  assert.equal((await submit()).status, "queued");
  history.record({ task: "coordinator", kind: "ready", invocationId: "start", attempt: 0,
    detail: "Project accepted (" + mode + ", " + storage + ")" });
  gates.get("coordinator")!.abort();

  function identify(notice: Notice): Notice {
    return notice.task === "coordinator" ? notice : { ...notice, invocationId: assignment(run.runId, notice.task) };
  }

  async function handle(notice: Notice) {
    signal.throwIfAborted();
    history.record(identify(notice));
    if (notice.kind === "ready") gates.get(notice.task)!.abort();
    if (controls.interactive) await delay(320, undefined, { signal });
    while (controls.paused) await delay(75, undefined, { signal });
    if (!boundaries.has(notice.kind) || notice.attempt >= protectedAttempt) return false;
    const id = notice.task + "/" + notice.kind;
    const scripted = controls.automatic && scriptedCrash(notice) && !injected.has(id);
    const manual = controls.crashes.delete(notice.task);
    if (scripted) injected.add(id);
    return scripted || manual;
  }

  async function supervise(task: Task) {
    const gate = gates.get(task)!.signal;
    if (!gate.aborted) await once(gate, "abort", { signal });
    const volume = resource();
    const volumes = new Map<string, Placement>();
    let restarted = false;
    try {
      for (;;) {
        signal.throwIfAborted();
        const host = restarted ? replacement : first;
        const context = restarted && run.to ? run.to : run.from;
        const placement = { context, storage, name: resource(), volume };
        if (task !== "coordinator" && storage === "volume") volumes.set(host, placement);
        const lost = await attempt({ task, connection, placement, host, mode }, signal, handle);
        if (!lost) return;
        history.record({ ...identify(lost), kind: "interrupted",
          detail: "SIGKILL after " + lost.kind + ". Waiting for lease expiry." });
        restarted = true;
      }
    } catch (error) {
      const previous = history.events.filter(e => e.task === task).at(-1);
      if (!signal.aborted && previous?.kind !== "failed") {
        history.record({ task, attempt: previous?.attempt ?? 0,
          kind: "failed", detail: "Stopped before verification. Inspect the last confirmed event." });
      }
      throw error;
    } finally {
      await Promise.all(Array.from(volumes.values(), cleanupVolume));
    }
  }

  const team = tasks.map(task => supervise(task).catch(error => {
    stop.abort(error);
    throw error;
  }));
  await Promise.allSettled(team);
  signal.throwIfAborted();
  assert.equal((await submit()).status, "succeeded", "A retry must recover the original result");
  const result = await prove(client, run);
  signal.throwIfAborted();
  const clean: Placement = { storage: "tmpfs", name: resource(), volume: resource(), context: run.to ?? run.from };
  try {
    assert.equal(await hostId(clean.context), replacement, "Verification host changed");
    await using box = await startBox(clean);
    await box.write(result.files);
    assert.deepEqual(await box.read(), result.files);
    assert.equal(await box.runTests(), result.files["results.txt"], "The assembled project must reproduce the test report");
  } finally {
    await cleanupBox(clean);
  }
  return result;
}
