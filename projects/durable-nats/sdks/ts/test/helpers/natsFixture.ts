import { spawn } from "node:child_process";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { randomUUID } from "node:crypto";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { z } from "zod";
import { killServer } from "./spawnServer.ts";
import { CONTAINER_CLEANUP_TIMEOUT_MS, CONNECTION_CLEANUP_TIMEOUT_MS, SERVER_CLEANUP_TIMEOUT_MS } from "./fixtureBudget.ts";
import type { ChildProcess } from "node:child_process";

export const ContainerId = z.string().regex(/^[0-9a-f]{64}$/).brand<"ContainerId">();
const Options = z.object({
  command: z.object({
    executable: z.string().min(1),
    prefixArgs: z.array(z.string()).default([]),
  }).default({ executable: "docker", prefixArgs: [] }),
  startupTimeoutMs: z.number().int().positive().max(60_000).default(30_000),
  cleanupTimeoutMs: z.number().int().positive().max(CONTAINER_CLEANUP_TIMEOUT_MS).default(CONTAINER_CLEANUP_TIMEOUT_MS),
  maxOutputBytes: z.number().int().positive().max(1_048_576).default(65_536),
  receiptRoot: z.string().min(1).optional(),
});
export const LIVE_RUN_LABEL = "durable-ts-live-run";
const StartInput = z.object({
  name: z.string().regex(/^[a-zA-Z0-9][a-zA-Z0-9_.-]*$/),
  port: z.number().int().min(1).max(65_535),
  runId: z.string().regex(/^[a-zA-Z0-9][a-zA-Z0-9_.-]*$/).optional(),
  image: z.string().min(1).optional(),
  config: z.string().min(1).optional(),
});
const Operation = z.discriminatedUnion("kind", [
  z.object({ kind: z.literal("info") }),
  z.object({ kind: z.literal("create"), name: StartInput.shape.name, port: StartInput.shape.port, cidFile: z.string().min(1), owner: z.uuid(), runId: StartInput.shape.runId, image: StartInput.shape.image, configPath: z.string().min(1).optional() }),
  z.object({ kind: z.literal("inspectNamed"), name: StartInput.shape.name, labelKey: z.string().regex(/^[a-zA-Z0-9_.-]+$/) }),
  z.object({ kind: z.literal("recover"), owner: z.uuid() }),
  z.object({ kind: z.literal("start"), id: ContainerId }),
  z.object({ kind: z.literal("stop"), id: ContainerId }),
  z.object({ kind: z.literal("remove"), id: ContainerId }),
  z.object({ kind: z.literal("inspect"), id: ContainerId }),
]);
const CommandResult = z.object({
  stage: z.enum(["info", "create", "recover", "start", "stop", "remove", "inspect", "inspectNamed"]),
  target: ContainerId.nullable(),
  status: z.number().int().nullable(),
  signal: z.string().nullable(),
  pid: z.number().int().positive().nullable(),
  elapsedMs: z.number().int().nonnegative(),
  stdout: z.string(),
  stderr: z.string(),
  timedOut: z.boolean(),
  outputExceeded: z.boolean(),
  error: z.string().nullable(),
});

export type Id = z.infer<typeof ContainerId>;
export type Result = z.infer<typeof CommandResult>;
export type FixtureOptions = z.input<typeof Options>;
export type CleanupReceipt = { id: Id; absent: boolean; elapsedMs: number; commands: Result[] };

export class FixtureError extends Error {
  readonly commands: readonly Result[];
  readonly id?: Id | undefined;
  readonly custody?: { directory: string; owner: string } | undefined;
  readonly absenceConfirmed: boolean;

  constructor(message: string, commands: readonly Result[], id?: Id,
    custody?: { directory: string; owner: string }, absenceConfirmed = false) {
    super(`${message}; ${commands.map((r) => `${r.stage}: status=${r.status}, signal=${r.signal}, timeout=${r.timedOut}, elapsed=${r.elapsedMs}ms${r.error ? `, error=${r.error}` : ""}${r.stderr ? `, stderr=${r.stderr}` : ""}`).join("; ")}`);
    this.name = "FixtureError";
    this.commands = commands;
    this.id = id;
    this.custody = custody;
    this.absenceConfirmed = absenceConfirmed;
  }
}

export class Deadline {
  readonly end: number;
  constructor(milliseconds: number) { this.end = performance.now() + milliseconds; }
  remaining(): number { return Math.max(0, Math.floor(this.end - performance.now())); }
  reserve(milliseconds: number): Deadline {
    return new Deadline(Math.max(0, this.remaining() - milliseconds));
  }
}

function argumentsFor(operation: z.infer<typeof Operation>): string[] {
  switch (operation.kind) {
    case "info": return ["info", "--format", "{{.ServerVersion}}"];
    case "create": {
      const labels = ["--label", `durable-nats-test-owner=${operation.owner}`];
      if (operation.runId) labels.push("--label", `${LIVE_RUN_LABEL}=${operation.runId}`);
      const config = operation.configPath === undefined
        ? []
        : ["-v", `${operation.configPath}:/etc/nats/nats.conf:ro`];
      const configArgs = operation.configPath === undefined
        ? []
        : ["-c", "/etc/nats/nats.conf"];
      return [
        "create",
        "--cidfile",
        operation.cidFile,
        ...labels,
        "--name",
        operation.name,
        "-p",
        `${operation.port}:4222`,
        ...config,
        operation.image ?? "nats:2.14.6",
        "-js",
        ...configArgs,
      ];
    }
    case "inspectNamed": return ["inspect", "--format", `{{.Id}}\t{{.Name}}\t{{index .Config.Labels "${operation.labelKey}"}}`, operation.name];
    case "recover": return ["ps", "--all", "--filter", `label=durable-nats-test-owner=${operation.owner}`, "--no-trunc", "--format", "{{.ID}}"];
    case "start": return ["start", operation.id];
    case "stop": return ["stop", "--timeout", "2", operation.id];
    case "remove": return ["rm", "--force", operation.id];
    case "inspect": return ["inspect", "--format", "{{.Id}}", operation.id];
  }
}

export function succeeded(result: Result): boolean {
  return result.status === 0 && !result.timedOut && !result.outputExceeded && result.error === null;
}

export function missing(result: Result, id: Id): boolean {
  return result.status !== 0 && !result.timedOut && !result.outputExceeded && result.error === null
    && result.stderr.split(/\r?\n/).some((line) => new RegExp(`^\\s*(?:error(?: response from daemon)?:\\s*)?no such (?:object|container):\\s*${id}\\s*$`, "i").test(line));
}

export class DockerCommands {
  readonly options: z.infer<typeof Options>;
  constructor(options: FixtureOptions) { this.options = Options.parse(options); }

  async run(input: z.infer<typeof Operation>, deadline: Deadline): Promise<Result> {
    const operation = Operation.parse(input);
    const timeoutMs = deadline.remaining();
    if (timeoutMs === 0) {
      return CommandResult.parse({ stage: operation.kind, target: "id" in operation ? operation.id : null, status: null, signal: null, pid: null,
        elapsedMs: 0, stdout: "", stderr: "", timedOut: true, outputExceeded: false, error: "deadline exhausted" });
    }
    const started = performance.now();
    return new Promise<Result>((resolve) => {
      const { executable, prefixArgs } = this.options.command;
      const child = spawn(executable, [...prefixArgs, ...argumentsFor(operation)], {
        stdio: ["ignore", "pipe", "pipe"], detached: process.platform !== "win32",
      });
      let stdout = Buffer.alloc(0);
      let stderr = Buffer.alloc(0);
      let timedOut = false;
      let outputExceeded = false;
      let error: string | null = null;
      let escalation: ReturnType<typeof setTimeout> | undefined;
      const signal = (value: NodeJS.Signals) => {
        try {
          if (process.platform !== "win32" && child.pid) process.kill(-child.pid, value);
          else child.kill(value);
        } catch (cause) {
          if ((cause as NodeJS.ErrnoException).code !== "ESRCH") error = (cause as Error).name;
        }
      };
      const cancel = () => {
        signal("SIGTERM");
        escalation ??= setTimeout(() => signal("SIGKILL"), 100);
      };
      const collect = (stream: "stdout" | "stderr", data: Buffer) => {
        const value = stream === "stdout" ? stdout : stderr;
        const remaining = Math.max(0, this.options.maxOutputBytes - stdout.length - stderr.length);
        const bounded = Buffer.concat([value, data.subarray(0, remaining)]);
        if (stream === "stdout") stdout = bounded; else stderr = bounded;
        if (data.length > remaining) { outputExceeded = true; cancel(); }
      };
      child.stdout.on("data", (data: Buffer) => collect("stdout", data));
      child.stderr.on("data", (data: Buffer) => collect("stderr", data));
      child.once("error", (cause: NodeJS.ErrnoException) => { error = cause.code ?? cause.name; });
      const timer = setTimeout(() => { timedOut = true; cancel(); }, timeoutMs);
      child.once("close", (status, exitSignal) => {
        clearTimeout(timer);
        clearTimeout(escalation);
        resolve(CommandResult.parse({ stage: operation.kind, target: "id" in operation ? operation.id : null, status, signal: exitSignal, pid: child.pid ?? null,
          elapsedMs: Math.ceil(performance.now() - started), stdout: stdout.toString(), stderr: stderr.toString(),
          timedOut, outputExceeded, error }));
      });
    });
  }
}

export class NatsFixture {
  #disposal: Promise<CleanupReceipt> | undefined;
  readonly id: Id;
  readonly url: string;
  private readonly docker: DockerCommands;
  private readonly custody: { directory: string; owner: string };

  private constructor(id: Id, url: string, docker: DockerCommands,
    custody: { directory: string; owner: string }) {
    this.id = id;
    this.url = url;
    this.docker = docker;
    this.custody = custody;
  }

  static async start(input: z.input<typeof StartInput>, options: FixtureOptions = {}): Promise<NatsFixture> {
    const { name, port, runId, image, config } = StartInput.parse(input);
    const docker = new DockerCommands(options);
    const directory = await mkdtemp(join(docker.options.receiptRoot ?? tmpdir(), "durable-nats-fixture-"));
    const cidFile = join(directory, "container.id");
    const configPath = config === undefined ? undefined : join(directory, "nats.conf");
    const custody = { directory, owner: randomUUID() };
    const receipt = join(directory, "custody.json");
    const deadline = new Deadline(docker.options.startupTimeoutMs);
    const commands: Result[] = [];
    let fixture: NatsFixture | undefined;
    await writeFile(receipt, JSON.stringify({ phase: "creating", ...custody, name, port }));
    if (configPath !== undefined && config !== undefined) {
      await writeFile(configPath, config);
    }
    try {
      const created = await docker.run({ kind: "create", name, port, cidFile, owner: custody.owner, ...(runId ? { runId } : {}), ...(image ? { image } : {}), ...(configPath !== undefined ? { configPath } : {}) }, deadline);
      commands.push(created);
      const acknowledged = ContainerId.safeParse(created.stdout.trim());
      const cid = ContainerId.safeParse(await readFile(cidFile, "utf8").then((value) => value.trim()).catch(() => undefined));
      const proofs = new Set<Id>();
      if (acknowledged.success) proofs.add(acknowledged.data);
      if (cid.success) proofs.add(cid.data);
      let owned: Id | undefined;
      if (proofs.size === 1) owned = [...proofs][0];
      else {
        const recovered = await docker.run({ kind: "recover", owner: custody.owner }, new Deadline(5_000));
        commands.push(recovered);
        const recoveredIds = z.array(ContainerId).safeParse(recovered.stdout.trim() ? recovered.stdout.trim().split(/\r?\n/) : []);
        if (succeeded(recovered) && recoveredIds.success && recoveredIds.data.length === 1) owned = recoveredIds.data[0];
      }
      if (owned) fixture = new NatsFixture(owned, `nats://127.0.0.1:${port}`, docker, custody);
      if (!succeeded(created) || !acknowledged.success || !cid.success || acknowledged.data !== cid.data || !fixture) {
        throw new FixtureError("container creation was not acknowledged with consistent owned proofs", commands, owned, custody);
      }
      const started = await docker.run({ kind: "start", id: fixture.id }, deadline);
      commands.push(started);
      if (!succeeded(started)) throw new FixtureError("owned container start failed", commands, fixture.id, custody);
      await writeFile(receipt, JSON.stringify({ phase: "running", ...custody, id: fixture.id, commands }));
      return fixture;
    } catch (cause) {
      const errors: unknown[] = [];
      if (fixture) {
        try { commands.push(...(await fixture.dispose()).commands); } catch (cleanup) { errors.push(cleanup); }
      } else {
        await writeFile(receipt, JSON.stringify({ phase: "unresolved", ...custody, name, port, commands }));
      }
      errors.unshift(new FixtureError(`NATS fixture startup failed: ${cause instanceof Error ? cause.message : String(cause)}`, commands, fixture?.id, custody));
      throw new AggregateError(errors, "NATS fixture startup failed");
    }
  }

  dispose(): Promise<CleanupReceipt> {
    return this.#disposal ??= this.cleanup();
  }

  private async cleanup(): Promise<CleanupReceipt> {
    const started = performance.now();
    const budget = this.docker.options.cleanupTimeoutMs;
    const deadline = new Deadline(budget);
    const commands: Result[] = [];
    const failures: string[] = [];
    const stopped = await this.docker.run({ kind: "stop", id: this.id }, deadline.reserve(Math.min(15_000, Math.floor(budget / 2))));
    commands.push(stopped);
    if (!succeeded(stopped) && !missing(stopped, this.id)) failures.push("graceful stop failed");
    const removed = await this.docker.run({ kind: "remove", id: this.id }, deadline.reserve(Math.min(2_000, Math.floor(budget / 10))));
    commands.push(removed);
    if (!succeeded(removed) && !missing(removed, this.id)) failures.push("owned removal failed");
    let absent = false;
    while (deadline.remaining() > 0) {
      const inspected = await this.docker.run({ kind: "inspect", id: this.id }, deadline);
      commands.push(inspected);
      if (missing(inspected, this.id)) { absent = true; break; }
      if (!succeeded(inspected) || !ContainerId.safeParse(inspected.stdout.trim()).success || inspected.stdout.trim() !== this.id) {
        failures.push("owned absence inspection failed");
        break;
      }
      await new Promise((resolve) => setTimeout(resolve, Math.min(100, deadline.remaining())));
    }
    if (!absent) failures.push("owned container absence was not confirmed before the deadline");
    if (absent) await rm(this.custody.directory, { recursive: true, force: true });
    else await writeFile(join(this.custody.directory, "custody.json"), JSON.stringify({ phase: "cleanup-failed", ...this.custody, id: this.id, commands }));
    if (failures.length) throw new FixtureError(failures.join("; "), commands, this.id, this.custody, absent);
    return { id: this.id, absent, elapsedMs: Math.ceil(performance.now() - started), commands };
  }
}

async function bounded<T>(work: Promise<T>, milliseconds: number, stage: string): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    return await Promise.race([work, new Promise<never>((_, reject) => {
      timer = setTimeout(() => reject(new Error(`${stage} exceeded its fixture cleanup budget`)), milliseconds);
    })]);
  } finally { clearTimeout(timer); }
}

export async function cleanupFixture(input: {
  container?: NatsFixture | undefined;
  servers?: (ChildProcess | undefined)[];
  connections?: (() => Promise<void>)[];
}): Promise<void> {
  const errors: unknown[] = [];
  try {
    const results = await bounded(Promise.allSettled((input.connections ?? []).map((close) => Promise.resolve().then(close))), CONNECTION_CLEANUP_TIMEOUT_MS, "connection close");
    for (const result of results) if (result.status === "rejected") errors.push(result.reason);
  } catch (error) { errors.push(error); }
  try {
    const results = await bounded(Promise.allSettled((input.servers ?? []).map(killServer)), SERVER_CLEANUP_TIMEOUT_MS, "native server shutdown");
    for (const result of results) if (result.status === "rejected") errors.push(result.reason);
  } catch (error) { errors.push(error); }
  try { await input.container?.dispose(); } catch (error) { errors.push(error); }
  if (errors.length) throw new AggregateError(errors, "fixture cleanup failed");
}
