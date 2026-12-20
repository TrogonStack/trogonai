import { execFile, spawn, type ChildProcess } from "node:child_process";
import { randomBytes } from "node:crypto";
import { closeSync, constants as fsConstants, existsSync, mkdirSync, mkdtempSync, openSync, statSync } from "node:fs";
import { access, chmod, mkdir, readFile, rename, rm, stat, writeFile } from "node:fs/promises";
import { connect as netConnect, createServer } from "node:net";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { isDeepStrictEqual } from "node:util";
import { z } from "zod";
import {
  ContainerId,
  Deadline,
  DockerCommands,
  LIVE_RUN_LABEL,
  NatsFixture,
  missing,
  succeeded,
  type FixtureOptions,
  type Id,
} from "./natsFixture.ts";
import {
  ENGINE_CONSUMER_PREFIX,
  ENGINE_STREAM_NAMES,
  LiveIsolationError,
  cleanupExistingRecord,
  cleanupExistingState,
  connectNats,
  engineResources,
  listStreams,
  requestJson,
  snapshotAccount,
  snapshotDigest,
  type AccountSnapshot,
  type Credentials,
  type NatsLike,
} from "./liveSnapshot.ts";

export const E2E_ENV = "DURABLE_NATS_E2E";
export const REQUIRED_ENV = "DURABLE_NATS_LIVE_REQUIRED";
export const BINARY_ENV = "DURABLE_NATS_E2E_BINARY";
export const NATS_URL_ENV = "DURABLE_NATS_LIVE_NATS_URL";
export const CREDS_ENV = "DURABLE_NATS_LIVE_NATS_CREDS";
export const ANONYMOUS_ENV = "DURABLE_NATS_LIVE_NATS_ANONYMOUS";
export const DOCKER_ENV = "DURABLE_NATS_LIVE_DOCKER";
export const IMAGE_ENV = "DURABLE_NATS_LIVE_BROKER_IMAGE";
export const RECORD_ENV = "DURABLE_NATS_LIVE_RECORD";

export const DEFAULT_IMAGE = "nats:2.14.6";
export const WATCHDOG_EXIT_TIMEOUT_MS = 5_000;
export const ENGINE_TERM_GRACE_MS = 2_000;
export const ENGINE_KILL_GRACE_MS = 1_000;
export const WATCHDOG_POLL_MS = 200;
export const LOCK_TIMEOUT_MS = 30_000;

export const REASON_CONTAINER_RUNTIME =
  "container runtime unavailable: docker CLI or daemon not reachable";
export const REASON_ENGINE_BINARY =
  "engine binary missing or not executable: set DURABLE_NATS_E2E_BINARY";
export const REASON_BROKER_UNREACHABLE =
  "broker unreachable: check DURABLE_NATS_LIVE_NATS_URL";
export const REASON_ISOLATION_CONFIG =
  "isolation not satisfiable: existing broker profile requires a dedicated account; set DURABLE_NATS_LIVE_NATS_CREDS or DURABLE_NATS_LIVE_NATS_ANONYMOUS=1";
export const REASON_ENGINE_START = "engine failed to start";
export const ENGINE_START_ATTEMPTS = 3;
export const ENGINE_READY_BANNER = "Server started.";

const RUN_ID_PATTERN = /^[a-z0-9][a-z0-9-]{0,79}$/;
const WATCHDOG_FILE = fileURLToPath(new URL("./liveWatchdog.ts", import.meta.url));
const REPO_ROOT = fileURLToPath(new URL("../../../../", import.meta.url));
const DEFAULT_BINARY = fileURLToPath(
  new URL("../../../../target/debug/durable-nats", import.meta.url),
);

export type HarnessEnv = Record<string, string | undefined>;

export class LivePrerequisiteError extends Error {
  readonly reason: string;

  constructor(reason: string) {
    super(reason);
    this.name = "LivePrerequisiteError";
    this.reason = reason;
  }
}

export class LiveRequiredError extends Error {
  readonly reason: string;

  constructor(reason: string) {
    super(reason);
    this.name = "LiveRequiredError";
    this.reason = reason;
  }
}

export class LiveCleanupError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "LiveCleanupError";
  }
}

export type SkipContext = {
  skip(note?: string): never;
};

export type HarnessDeps = {
  now(): number;
  monotonic(): number;
  sleep(milliseconds: number): Promise<void>;
  processAlive(pid: number): Promise<boolean>;
  processCommand(pid: number): Promise<string>;
  signalGroup(pgid: number, signal: NodeJS.Signals): void;
  connect(url: string, credentials: Credentials | undefined): Promise<NatsLike>;
  spawn: typeof spawn;
};

export const LiveRunRecordSchema = z.object({
  run_id: z.string().default(""),
  profile: z.enum(["disposable", "existing"]).default("disposable"),
  parent_pid: z.number().int().nonnegative().default(0),
  created_at_ms: z.number().int().nonnegative().default(0),
  container_name: z.string().nullable().default(null),
  container_id: z.string().nullable().default(null),
  fixture_directory: z.string().nullable().default(null),
  engine_pid: z.number().int().positive().nullable().default(null),
  engine_pgid: z.number().int().positive().nullable().default(null),
  http_addr: z.string().nullable().default(null),
  binary: z.string().default(""),
  nats_url: z.string().nullable().default(null),
  broker_port: z.number().int().positive().nullable().default(null),
  before_streams: z.array(z.string()).optional(),
  before_consumers: z.record(z.string(), z.array(z.string())).optional(),
  before_digest: z.string().optional(),
  broker_resources: z.array(z.string()).optional(),
  broker_resources_removed: z.array(z.string()).optional(),
  credentials_source: z.string().optional(),
  phase: z.string().default("new"),
  cleanup_complete: z.boolean().default(false),
  cleanup_attempts: z.number().int().nonnegative().default(0),
  record_directory_owned: z.boolean().default(false),
  watchdog_pid: z.number().int().positive().nullable().default(null),
});

export type LiveRunRecord = z.infer<typeof LiveRunRecordSchema>;

const HarnessOptionsSchema = z.object({
  runId: z.string().regex(RUN_ID_PATTERN).optional(),
  extraArgs: z.array(z.string()).optional(),
  brokerConfig: z.string().min(1).optional(),
  env: z.custom<HarnessEnv>().optional(),
  deps: z.custom<Partial<HarnessDeps>>().optional(),
  docker: z.custom<FixtureOptions>().optional(),
  recordPath: z.string().min(1).optional(),
});

export type HarnessOptions = z.input<typeof HarnessOptionsSchema>;

export type LiveEngine = {
  readonly runId: string;
  readonly profile: "disposable" | "existing";
  readonly natsUrl: string;
  readonly httpUrl: string;
  readonly httpAddr: string;
  readonly binary: string;
  readonly recordPath: string;
  readonly logPath: string;
  readonly containerName: string | null;
  readonly containerId: string | null;
  readonly enginePid: number | null;
  stopBroker(): Promise<void>;
  startBroker(): Promise<void>;
  restartBroker(): Promise<void>;
};

export function liveEnabled(env: HarnessEnv = process.env): boolean {
  return Boolean(env[E2E_ENV]);
}

export function requiredMode(env: HarnessEnv = process.env): boolean {
  return Boolean(env[REQUIRED_ENV]);
}

export function skipOrFail(
  context: SkipContext,
  reason: string,
  env: HarnessEnv = process.env,
): never {
  if (requiredMode(env)) throw new LiveRequiredError(reason);
  context.skip(reason);
}

export function newRunId(
  now: number = Date.now(),
  pid: number = process.pid,
  random: string = randomBytes(4).toString("hex"),
): string {
  return `${now.toString(16)}-${pid.toString(16)}-${random}`;
}

export function redactUrl(url: string): string {
  return url.replace(/^([a-z][a-z0-9+.-]*:\/\/)[^@/]+@/i, "$1");
}

export function engineBinary(env: HarnessEnv = process.env): string {
  return env[BINARY_ENV] || DEFAULT_BINARY;
}

export function brokerImage(env: HarnessEnv = process.env): string {
  return env[IMAGE_ENV] || DEFAULT_IMAGE;
}

function ps(pid: number, format: string): Promise<string> {
  return new Promise((resolve) => {
    execFile(
      "ps",
      ["-p", String(pid), "-o", format],
      { timeout: 5_000 },
      (error, stdout) => resolve(error ? "" : stdout.trim()),
    );
  });
}

async function defaultProcessAlive(pid: number): Promise<boolean> {
  if (!Number.isInteger(pid) || pid <= 0) return false;
  try {
    process.kill(pid, 0);
  } catch (error) {
    return (error as NodeJS.ErrnoException).code === "EPERM";
  }
  const state = await ps(pid, "stat=");
  if (state.startsWith("Z")) return false;
  return true;
}

function defaultSignalGroup(pgid: number, signal: NodeJS.Signals): void {
  if (!Number.isInteger(pgid) || pgid <= 0) return;
  try {
    process.kill(-pgid, signal);
    return;
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code !== "ESRCH") throw error;
  }
  try {
    process.kill(pgid, signal);
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code !== "ESRCH") throw error;
  }
}

export const defaultDeps: HarnessDeps = {
  now: () => Date.now(),
  monotonic: () => performance.now(),
  sleep: (milliseconds) => new Promise((resolve) => setTimeout(resolve, milliseconds)),
  processAlive: defaultProcessAlive,
  processCommand: (pid) => ps(pid, "command="),
  signalGroup: defaultSignalGroup,
  connect: connectNats,
  spawn,
};

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

async function readJsonFile(path: string): Promise<unknown> {
  return JSON.parse(await readFile(path, "utf8"));
}

export async function readRunRecord(path: string): Promise<LiveRunRecord | undefined> {
  try {
    const parsed = LiveRunRecordSchema.safeParse(await readJsonFile(path));
    return parsed.success ? parsed.data : undefined;
  } catch {
    return undefined;
  }
}

export async function writeRunRecord(path: string, record: LiveRunRecord): Promise<void> {
  const parsed = LiveRunRecordSchema.parse(record);
  await mkdir(dirname(path), { recursive: true });
  const temporary = `${path}.${process.pid}.tmp`;
  await writeFile(temporary, JSON.stringify(parsed, null, 2), { mode: 0o600 });
  await chmod(temporary, 0o600);
  await rename(temporary, path);
}

export async function loadCredentials(
  url: string,
  credentialsPath: string | undefined,
): Promise<Credentials | undefined> {
  if (credentialsPath) {
    let raw: string;
    try {
      raw = await readFile(credentialsPath, "utf8");
    } catch (error) {
      throw new LivePrerequisiteError(
        "credentials file unreadable: DURABLE_NATS_LIVE_NATS_CREDS",
      );
    }
    let decoded: unknown;
    try {
      decoded = JSON.parse(raw);
    } catch {
      throw new LivePrerequisiteError(
        "credentials file invalid: DURABLE_NATS_LIVE_NATS_CREDS",
      );
    }
    const schema = z.object({
      token: z.string().optional(),
      user: z.string().optional(),
      password: z.string().optional(),
    });
    const parsed = schema.safeParse(decoded);
    if (!parsed.success || (parsed.data.token === undefined && parsed.data.user === undefined)) {
      throw new LivePrerequisiteError(
        "credentials file invalid: DURABLE_NATS_LIVE_NATS_CREDS",
      );
    }
    const credentials: Credentials = {};
    if (parsed.data.token !== undefined) credentials.token = parsed.data.token;
    if (parsed.data.user !== undefined) credentials.user = parsed.data.user;
    if (parsed.data.password !== undefined) credentials.password = parsed.data.password;
    return credentials;
  }
  let parsed: URL;
  try {
    parsed = new URL(url);
  } catch {
    return undefined;
  }
  if (!parsed.username) return undefined;
  return {
    user: decodeURIComponent(parsed.username),
    password: decodeURIComponent(parsed.password),
  };
}

function recordLocation(
  runId: string,
  configured: string | undefined,
  explicit: string | undefined,
): { path: string; owned: boolean } {
  if (explicit) {
    mkdirSync(dirname(explicit), { recursive: true });
    return { path: explicit, owned: false };
  }
  if (configured) {
    if (existsSync(configured) && statSync(configured).isDirectory()) {
      return { path: join(configured, `${runId}.json`), owned: false };
    }
    mkdirSync(dirname(configured), { recursive: true });
    return { path: configured, owned: false };
  }
  const directory = mkdtempSync(join(tmpdir(), "durable-ts-live-"));
  return { path: join(directory, `${runId}.json`), owned: true };
}

function freePort(): Promise<number> {
  return new Promise((resolve, reject) => {
    const server = createServer();
    server.once("error", reject);
    server.listen(0, "127.0.0.1", () => {
      const address = server.address();
      if (!address || typeof address === "string") {
        server.close(() => reject(new Error("missing broker port")));
        return;
      }
      const port = address.port;
      server.close((error) => (error ? reject(error) : resolve(port)));
    });
  });
}

function portOpen(port: number, timeoutMs = 500): Promise<boolean> {
  return new Promise((resolve) => {
    const socket = netConnect({ port, host: "127.0.0.1" });
    const finish = (open: boolean): void => {
      socket.removeAllListeners();
      socket.destroy();
      resolve(open);
    };
    socket.once("timeout", () => finish(false));
    socket.once("error", () => finish(false));
    socket.once("connect", () => finish(true));
    socket.setTimeout(timeoutMs);
  });
}

/**
 * True when the engine appended its start-up banner to its log after `offset`.
 * The banner is printed only once the engine has bound its own listener, so
 * unlike a TCP connect it cannot be satisfied by another process holding the port.
 */
async function engineLoggedReady(logPath: string, offset: number): Promise<boolean> {
  try {
    const text = (await readFile(logPath)).subarray(offset).toString("utf8");
    return text.includes(ENGINE_READY_BANNER);
  } catch {
    return false;
  }
}

async function waitForTcp(port: number, timeoutMs: number, deps: HarnessDeps): Promise<void> {
  const deadline = deps.monotonic() + timeoutMs;
  while (deps.monotonic() < deadline) {
    if (await portOpen(port)) return;
    await deps.sleep(50);
  }
  throw new LivePrerequisiteError("broker container did not become reachable");
}

export async function waitForJetStream(
  url: string,
  timeoutMs: number,
  deps: HarnessDeps,
): Promise<void> {
  const deadline = deps.monotonic() + timeoutMs;
  let last: unknown;
  while (deps.monotonic() < deadline) {
    let nc: NatsLike | undefined;
    try {
      nc = await deps.connect(url, undefined);
      const response = await requestJson(nc, "$JS.API.INFO");
      if (response["error"] === undefined) return;
    } catch (error) {
      last = error;
    } finally {
      await nc?.close().catch(() => undefined);
    }
    await deps.sleep(100);
  }
  throw new LivePrerequisiteError(
    `broker container did not become ready: ${errorMessage(last)}`,
  );
}

export async function inspectOwnedContainer(
  name: string,
  runId: string,
  docker: DockerCommands,
): Promise<{ id: Id; name: string; label: string } | undefined> {
  const result = await docker.run(
    { kind: "inspectNamed", name, labelKey: LIVE_RUN_LABEL },
    new Deadline(20_000),
  );
  if (!succeeded(result)) {
    const absent = result.status !== 0 &&
      !result.timedOut &&
      !result.outputExceeded &&
      result.error === null &&
      result.stderr
        .split(/\r?\n/)
        .some((line) =>
          new RegExp(
            `^\\s*(?:error(?: response from daemon)?:\\s*)?no such (?:object|container):\\s*${name}\\s*$`,
            "i",
          ).test(line),
        );
    if (absent) return undefined;
    throw new LiveCleanupError("broker container inspection failed");
  }
  const parts = result.stdout.replace(/\n$/, "").split("\t");
  if (parts.length !== 3) throw new LiveCleanupError("broker container inspection failed");
  const [rawId, rawName, label] = parts;
  const id = ContainerId.safeParse(rawId);
  if (!id.success || rawName === undefined || label === undefined) {
    throw new LiveCleanupError("broker container inspection failed");
  }
  const normalizedName = rawName.replace(/^\//, "");
  if (normalizedName !== name || label !== runId) return undefined;
  return { id: id.data, name: normalizedName, label };
}

export async function removeOwnedContainer(
  name: string,
  runId: string,
  docker: DockerCommands,
  deps: HarnessDeps,
): Promise<boolean> {
  const owned = await inspectOwnedContainer(name, runId, docker);
  if (!owned) return false;
  const removed = await docker.run({ kind: "remove", id: owned.id }, new Deadline(60_000));
  if (!succeeded(removed) && !missing(removed, owned.id)) {
    throw new LiveCleanupError("owned broker container removal failed");
  }
  const deadline = deps.monotonic() + 10_000;
  while (deps.monotonic() < deadline) {
    const inspected = await docker.run({ kind: "inspect", id: owned.id }, new Deadline(5_000));
    if (missing(inspected, owned.id)) return true;
    if (!succeeded(inspected)) {
      throw new LiveCleanupError("owned broker container absence inspection failed");
    }
    await deps.sleep(100);
  }
  throw new LiveCleanupError("owned broker container absence was not confirmed");
}

export async function processMatches(
  pid: number,
  binary: string,
  httpAddr: string,
  deps: HarnessDeps = defaultDeps,
): Promise<boolean> {
  const command = await deps.processCommand(pid);
  return command.includes(binary) && command.includes("connect-serve") && command.includes(httpAddr);
}

export async function terminatePid(
  pid: number,
  pgid: number,
  deps: HarnessDeps = defaultDeps,
): Promise<void> {
  if (!(await deps.processAlive(pid))) return;
  deps.signalGroup(pgid, "SIGTERM");
  const terminateDeadline = deps.monotonic() + ENGINE_TERM_GRACE_MS;
  while (deps.monotonic() < terminateDeadline) {
    if (!(await deps.processAlive(pid))) return;
    await deps.sleep(50);
  }
  deps.signalGroup(pgid, "SIGKILL");
  const killDeadline = deps.monotonic() + ENGINE_KILL_GRACE_MS;
  while (deps.monotonic() < killDeadline) {
    if (!(await deps.processAlive(pid))) return;
    await deps.sleep(50);
  }
  throw new LiveCleanupError(`engine process ${pid} did not exit after SIGKILL`);
}

export async function stopEngineRecord(
  record: LiveRunRecord,
  deps: HarnessDeps = defaultDeps,
): Promise<void> {
  const pid = record.engine_pid;
  if (!pid || !record.binary || !record.http_addr) return;
  if (await processMatches(pid, record.binary, record.http_addr, deps)) {
    await terminatePid(pid, record.engine_pgid ?? pid, deps);
  }
}

async function acquireLock(
  path: string,
  deps: HarnessDeps,
): Promise<() => Promise<void>> {
  const token = `${process.pid}-${randomBytes(4).toString("hex")}`;
  const deadline = deps.monotonic() + LOCK_TIMEOUT_MS;
  while (true) {
    try {
      await mkdir(path);
      await writeFile(join(path, "owner.json"), JSON.stringify({ pid: process.pid, token }));
      return async () => {
        await rm(path, { recursive: true, force: true });
      };
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== "EEXIST") throw error;
      const owner = await readJsonFile(join(path, "owner.json")).catch(() => undefined);
      const ownerPid = z
        .object({ pid: z.number().int().positive() })
        .safeParse(owner);
      if (ownerPid.success && !(await deps.processAlive(ownerPid.data.pid))) {
        await rm(path, { recursive: true, force: true });
        continue;
      }
      if (deps.monotonic() >= deadline) {
        throw new LiveCleanupError("cleanup lock timed out");
      }
      await deps.sleep(100);
    }
  }
}

export type CleanupContext = {
  env: HarnessEnv;
  deps: HarnessDeps;
  docker: DockerCommands;
};

export async function cleanupRecord(
  record: LiveRunRecord,
  context: CleanupContext,
): Promise<void> {
  await stopEngineRecord(record, context.deps);
  if (record.profile === "disposable") {
    if (record.container_name) {
      await removeOwnedContainer(
        record.container_name,
        record.run_id,
        context.docker,
        context.deps,
      );
    }
    if (record.fixture_directory) {
      await rm(record.fixture_directory, { recursive: true, force: true });
    }
    return;
  }
  const url = context.env[NATS_URL_ENV];
  if (!url) return;
  const credentials = await loadCredentials(url, context.env[CREDS_ENV]);
  await cleanupExistingRecord(record, url, credentials, context.deps.connect);
}

export class LiveHarness {
  readonly runId: string;
  readonly profile: "disposable" | "existing";
  readonly env: HarnessEnv;
  readonly brokerConfig: string | undefined;
  readonly recordPath: string;
  readonly recordDirectoryOwned: boolean;
  readonly extraArgs: string[];
  readonly docker: DockerCommands;
  readonly deps: HarnessDeps;
  private readonly dockerOptions: FixtureOptions;
  private record: LiveRunRecord;
  private fixture: NatsFixture | undefined;
  private engineChild: ChildProcess | undefined;
  private watchdog: ChildProcess | undefined;
  private credentials: Credentials | undefined;
  private natsUrl: string | undefined;
  private before: AccountSnapshot | undefined;
  private closed = false;
  private handlersInstalled = false;
  private signalHandlers: { signal: NodeJS.Signals; handler: () => void }[] = [];
  watchdogStarts = 0;

  constructor(options: HarnessOptions = {}) {
    const parsed = HarnessOptionsSchema.parse(options);
    this.env = parsed.env ?? process.env;
    this.deps = { ...defaultDeps, ...(parsed.deps ?? {}) };
    this.runId = parsed.runId ?? newRunId(this.deps.now());
    this.profile = this.env[NATS_URL_ENV] ? "existing" : "disposable";
    this.extraArgs = parsed.extraArgs ?? [];
    this.brokerConfig = parsed.brokerConfig;
    const location = recordLocation(this.runId, this.env[RECORD_ENV], parsed.recordPath);
    this.recordPath = location.path;
    this.recordDirectoryOwned = location.owned;
    const dockerOverrides = parsed.docker ?? {};
    this.dockerOptions = {
      ...dockerOverrides,
      command: dockerOverrides.command ?? {
        executable: this.env[DOCKER_ENV] || "docker",
        prefixArgs: [],
      },
    };
    this.docker = new DockerCommands(this.dockerOptions);
    this.record = {
      run_id: this.runId,
      profile: this.profile,
      parent_pid: process.pid,
      created_at_ms: this.deps.now(),
      container_name:
        this.profile === "disposable" ? `durable-ts-live-${this.runId}` : null,
      container_id: null,
      fixture_directory: null,
      engine_pid: null,
      engine_pgid: null,
      http_addr: null,
      binary: engineBinary(this.env),
      nats_url: null,
      broker_port: null,
      phase: "new",
      cleanup_complete: false,
      cleanup_attempts: 0,
      record_directory_owned: this.recordDirectoryOwned,
      watchdog_pid: null,
    };
  }

  get currentRecord(): LiveRunRecord {
    return this.record;
  }

  get watchdogPid(): number | null {
    return this.watchdog?.pid ?? null;
  }

  async writeRecord(): Promise<void> {
    await writeRunRecord(this.recordPath, this.record);
  }

  private installSignalHandlers(): void {
    if (this.handlersInstalled) return;
    this.handlersInstalled = true;
    for (const [signal, exitCode] of [
      ["SIGINT", 130],
      ["SIGTERM", 143],
    ] as const) {
      const handler = (): void => {
        void this.close()
          .catch(() => undefined)
          .finally(() => process.exit(exitCode));
      };
      process.once(signal, handler);
      this.signalHandlers.push({ signal, handler });
    }
  }

  private restoreSignalHandlers(): void {
    for (const { signal, handler } of this.signalHandlers) {
      process.removeListener(signal, handler);
    }
    this.signalHandlers = [];
  }

  async start(): Promise<LiveEngine> {
    this.installSignalHandlers();
    try {
      if (this.profile === "existing") await this.startExisting();
      else await this.startDisposable();
    } catch (error) {
      try {
        await this.close();
      } catch {
        // Keep the original startup failure; the watchdog retries cleanup.
      }
      throw error;
    }
    this.record.phase = "ready";
    await this.writeRecord();
    return this.engine();
  }

  private async requireDocker(): Promise<void> {
    const result = await this.docker.run({ kind: "info" }, new Deadline(15_000));
    if (!succeeded(result) || result.stdout.trim() === "") {
      throw new LivePrerequisiteError(REASON_CONTAINER_RUNTIME);
    }
  }

  private async requireBinary(binary: string): Promise<void> {
    try {
      const info = await stat(binary);
      if (!info.isFile()) throw new Error("not a file");
      await access(binary, fsConstants.X_OK);
    } catch {
      throw new LivePrerequisiteError(REASON_ENGINE_BINARY);
    }
  }

  private async startDisposable(): Promise<void> {
    const binary = engineBinary(this.env);
    await this.requireBinary(binary);
    await this.requireDocker();
    this.record.binary = binary;
    this.record.phase = "starting-broker";
    this.record.container_name = `durable-ts-live-${this.runId}`;
    this.record.broker_port = await freePort();
    const fixtureDirectory = join(
      dirname(this.recordPath),
      `durable-ts-live-fixtures-${this.runId}`,
    );
    this.record.fixture_directory = fixtureDirectory;
    await this.writeRecord();
    await this.startWatchdog();
    await mkdir(fixtureDirectory, { recursive: true });
    let fixture: NatsFixture;
    try {
      fixture = await NatsFixture.start(
        {
          name: this.record.container_name,
          port: this.record.broker_port,
          runId: this.runId,
          image: brokerImage(this.env),
          ...(this.brokerConfig !== undefined ? { config: this.brokerConfig } : {}),
        },
        { ...this.dockerOptions, receiptRoot: fixtureDirectory },
      );
    } catch (error) {
      throw new LivePrerequisiteError(
        `broker container failed to start: ${errorMessage(error)}`,
      );
    }
    this.fixture = fixture;
    this.record.container_id = fixture.id;
    this.record.nats_url = redactUrl(fixture.url);
    await this.writeRecord();
    await waitForJetStream(fixture.url, 60_000, this.deps);
    await this.startEngine(binary, fixture.url);
    const nc = await this.deps.connect(fixture.url, undefined);
    let snapshot: AccountSnapshot;
    try {
      snapshot = await snapshotAccount(nc);
    } catch (error) {
      throw new LivePrerequisiteError(
        `broker container did not become ready: ${errorMessage(error)}`,
      );
    } finally {
      await nc.close().catch(() => undefined);
    }
    this.record.broker_resources = Object.keys(snapshot.streams).sort();
    await this.writeRecord();
  }

  private async startExisting(): Promise<void> {
    const binary = engineBinary(this.env);
    await this.requireBinary(binary);
    const url = this.env[NATS_URL_ENV];
    if (!url) throw new LivePrerequisiteError(REASON_BROKER_UNREACHABLE);
    const credentials = await loadCredentials(url, this.env[CREDS_ENV]);
    if (credentials === undefined && !this.env[ANONYMOUS_ENV]) {
      throw new LivePrerequisiteError(REASON_ISOLATION_CONFIG);
    }
    this.credentials = credentials;
    this.natsUrl = url;
    this.record.binary = binary;
    this.record.nats_url = redactUrl(url);
    this.record.credentials_source = this.env[CREDS_ENV]
      ? "file"
      : credentials
        ? "url"
        : "anonymous";
    this.record.phase = "checking-broker";
    await this.writeRecord();

    let before = await this.probeAndSnapshot(url, credentials);
    const found = engineResources(before);
    if (found.length > 0) {
      throw new LivePrerequisiteError(
        `isolation not satisfiable: broker account already has engine resources (${found.join(", ")}); supply a dedicated broker account via ${CREDS_ENV}`,
      );
    }
    if (credentials !== undefined) {
      await this.verifyEngineAccount(url, credentials);
      const probed = await this.probeAndSnapshot(url, credentials);
      if (!isDeepStrictEqual(probed, before)) {
        throw new LivePrerequisiteError(
          "isolation not satisfiable: account probe changed broker state",
        );
      }
      before = probed;
    }
    this.before = before;
    this.record.before_streams = Object.keys(before.streams).sort();
    this.record.before_consumers = Object.fromEntries(
      Object.entries(before.streams).map(([name, stream]) => [
        name,
        Object.keys(stream.consumers).sort(),
      ]),
    );
    this.record.before_digest = snapshotDigest(before);
    this.record.phase = "starting-engine";
    await this.writeRecord();
    await this.startWatchdog();
    await this.startEngine(binary, redactUrl(url));
    await this.verifyEngineResourcesVisible();
  }

  private async probeAndSnapshot(
    url: string,
    credentials: Credentials | undefined,
  ): Promise<AccountSnapshot> {
    let nc: NatsLike;
    try {
      nc = await this.deps.connect(url, credentials);
    } catch {
      throw new LivePrerequisiteError(REASON_BROKER_UNREACHABLE);
    }
    try {
      return await snapshotAccount(nc);
    } catch (error) {
      throw new LivePrerequisiteError(
        `isolation not satisfiable: cannot inspect broker account: ${errorMessage(error)}`,
      );
    } finally {
      await nc.close().catch(() => undefined);
    }
  }

  private async verifyEngineAccount(
    url: string,
    credentials: Credentials,
  ): Promise<void> {
    const marker = `durable-ts-live-probe-${this.runId}`;
    const nc = await this.deps.connect(url, credentials);
    try {
      const created = await requestJson(nc, `$JS.API.STREAM.CREATE.${marker}`, {
        name: marker,
        subjects: [`${marker}.probe`],
        storage: "memory",
      });
      if (created["error"] !== undefined) {
        throw new LivePrerequisiteError(
          "isolation not satisfiable: cannot create account probe",
        );
      }
      try {
        let anonymous: NatsLike;
        try {
          anonymous = await this.deps.connect(redactUrl(url), undefined);
        } catch {
          throw new LivePrerequisiteError(
            "isolation not satisfiable: engine cannot connect without broker credentials; configure the broker's no_auth_user to map anonymous clients to the dedicated account",
          );
        }
        let visible: boolean;
        try {
          visible = (await listStreams(anonymous)).includes(marker);
        } finally {
          await anonymous.close().catch(() => undefined);
        }
        if (!visible) {
          throw new LivePrerequisiteError(
            "isolation not satisfiable: engine would use a different broker account; map the broker's no_auth_user to the dedicated account",
          );
        }
      } finally {
        const deleted = await requestJson(nc, `$JS.API.STREAM.DELETE.${marker}`, {});
        if (deleted["error"] !== undefined && deleted["success"] !== true) {
          throw new LivePrerequisiteError(
            "isolation not satisfiable: cannot remove account probe",
          );
        }
      }
    } finally {
      await nc.close().catch(() => undefined);
    }
  }

  private async verifyEngineResourcesVisible(): Promise<void> {
    if (this.profile !== "existing" || !this.natsUrl) return;
    const nc = await this.deps.connect(this.natsUrl, this.credentials);
    let snapshot: AccountSnapshot;
    try {
      snapshot = await snapshotAccount(nc);
    } finally {
      await nc.close().catch(() => undefined);
    }
    const missingNames = [...ENGINE_STREAM_NAMES]
      .filter((name) => snapshot.streams[name] === undefined)
      .sort();
    if (missingNames.length > 0) {
      throw new LivePrerequisiteError(
        "isolation not satisfiable: engine did not create its resources in the supplied broker account",
      );
    }
  }

  /**
   * The engine binds its own port, so the one picked by freePort can be taken
   * before it does. Retry a failed start on a fresh port.
   */
  private async startEngine(binary: string, natsUrl: string): Promise<void> {
    let last: LivePrerequisiteError | undefined;
    for (let attempt = 0; attempt < ENGINE_START_ATTEMPTS; attempt++) {
      try {
        await this.startEngineOnce(binary, natsUrl);
        return;
      } catch (error) {
        if (!(error instanceof LivePrerequisiteError)) throw error;
        last = error;
        await stopEngineRecord(this.record, this.deps).catch(() => undefined);
      }
    }
    throw last ?? new LivePrerequisiteError(REASON_ENGINE_START);
  }

  private async startEngineOnce(binary: string, natsUrl: string): Promise<void> {
    const port = await freePort();
    const httpAddr = `127.0.0.1:${port}`;
    this.record.http_addr = httpAddr;
    this.record.engine_pid = null;
    await this.writeRecord();
    const logPath = `${this.recordPath}.engine.log`;
    const logOffset = existsSync(logPath) ? statSync(logPath).size : 0;
    const fd = openSync(logPath, "a");
    let child: ChildProcess;
    try {
      child = this.deps.spawn(
        binary,
        [
          "connect-serve",
          "--nats-url",
          natsUrl,
          "--http-addr",
          httpAddr,
          "--partitions",
          "1",
          ...this.extraArgs,
        ],
        {
          cwd: REPO_ROOT,
          env: { ...process.env, ...this.env },
          detached: true,
          stdio: ["ignore", fd, fd],
        },
      );
      child.once("error", () => undefined);
    } catch (error) {
      throw new LivePrerequisiteError(`${REASON_ENGINE_START}: ${errorMessage(error)}`);
    } finally {
      closeSync(fd);
    }
    this.engineChild = child;
    if (!child.pid) throw new LivePrerequisiteError(REASON_ENGINE_START);
    this.record.engine_pid = child.pid;
    this.record.engine_pgid = child.pid;
    await this.writeRecord();

    const deadline = this.deps.monotonic() + 30_000;
    while (this.deps.monotonic() < deadline) {
      if (child.exitCode !== null || child.signalCode !== null) {
        throw new LivePrerequisiteError(
          `${REASON_ENGINE_START}: exit status ${child.exitCode ?? child.signalCode}`,
        );
      }
      if (await engineLoggedReady(logPath, logOffset)) return;
      await this.deps.sleep(50);
    }
    throw new LivePrerequisiteError(`${REASON_ENGINE_START}: HTTP listener did not open`);
  }

  async startWatchdog(): Promise<void> {
    if (this.watchdog) return;
    this.watchdogStarts++;
    const logPath = `${this.recordPath}.watchdog.log`;
    const fd = openSync(logPath, "a");
    let child: ChildProcess;
    try {
      child = this.deps.spawn(
        process.execPath,
        [
          "--experimental-strip-types",
          WATCHDOG_FILE,
          this.recordPath,
          String(process.pid),
        ],
        {
          cwd: REPO_ROOT,
          env: { ...process.env, ...this.env },
          detached: true,
          stdio: ["ignore", fd, fd],
        },
      );
      child.once("error", () => undefined);
    } finally {
      closeSync(fd);
    }
    if (!child.pid) throw new LivePrerequisiteError("watchdog failed to start");
    child.unref();
    this.watchdog = child;
    await writeFile(`${this.recordPath}.watchdog.pid`, String(child.pid));
    this.record.watchdog_pid = child.pid;
    await this.writeRecord();
  }

  private engine(): LiveEngine {
    const harness = this;
    const httpAddr = this.record.http_addr;
    if (!httpAddr) throw new LivePrerequisiteError("engine did not start");
    return {
      runId: this.runId,
      profile: this.profile,
      natsUrl: this.record.nats_url ?? "",
      httpUrl: `http://${httpAddr}`,
      httpAddr,
      binary: this.record.binary,
      recordPath: this.recordPath,
      logPath: `${this.recordPath}.engine.log`,
      get containerName() {
        return harness.record.container_name;
      },
      get containerId() {
        return harness.record.container_id;
      },
      get enginePid() {
        return harness.record.engine_pid;
      },
      stopBroker: () => harness.stopBroker(),
      startBroker: () => harness.startBroker(),
      restartBroker: async () => {
        await harness.stopBroker();
        await harness.startBroker();
      },
    };
  }

  async stopBroker(): Promise<void> {
    if (this.profile !== "disposable") {
      throw new Error("an existing broker is not owned by the harness");
    }
    const name = this.record.container_name;
    if (!name) throw new LivePrerequisiteError("broker container is missing");
    const owned = await inspectOwnedContainer(name, this.runId, this.docker);
    if (!owned) throw new LivePrerequisiteError("broker container is missing");
    const stopped = await this.docker.run(
      { kind: "stop", id: owned.id },
      new Deadline(60_000),
    );
    if (!succeeded(stopped)) {
      throw new LivePrerequisiteError("broker container failed to stop");
    }
  }

  async startBroker(): Promise<void> {
    if (this.profile !== "disposable") {
      throw new Error("an existing broker is not owned by the harness");
    }
    const name = this.record.container_name;
    if (!name) throw new LivePrerequisiteError("broker container is missing");
    const owned = await inspectOwnedContainer(name, this.runId, this.docker);
    if (!owned) throw new LivePrerequisiteError("broker container is missing");
    const started = await this.docker.run(
      { kind: "start", id: owned.id },
      new Deadline(60_000),
    );
    if (!succeeded(started)) {
      throw new LivePrerequisiteError("broker container failed to start");
    }
    if (this.record.broker_port) {
      await waitForTcp(this.record.broker_port, 30_000, this.deps);
      await waitForJetStream(
        this.record.nats_url ?? `nats://127.0.0.1:${this.record.broker_port}`,
        60_000,
        this.deps,
      );
    }
  }

  private async cleanupExisting(record: LiveRunRecord): Promise<void> {
    if (!this.before || !this.natsUrl) return;
    const removed = await cleanupExistingState(
      this.before,
      this.natsUrl,
      this.credentials,
      this.deps.connect,
    );
    record.broker_resources_removed = removed;
  }

  private async reapWatchdog(): Promise<void> {
    const watchdog = this.watchdog;
    if (!watchdog) return;
    this.watchdog = undefined;
    if (watchdog.exitCode === null && watchdog.signalCode === null) {
      const exited = await new Promise<boolean>((resolve) => {
        const timer = setTimeout(() => resolve(false), WATCHDOG_EXIT_TIMEOUT_MS);
        watchdog.once("exit", () => {
          clearTimeout(timer);
          resolve(true);
        });
      });
      if (!exited) {
        try {
          watchdog.kill("SIGKILL");
        } catch {
          // Already gone.
        }
        await new Promise<void>((resolve) => watchdog.once("exit", () => resolve()));
      }
    }
  }

  async close(): Promise<void> {
    if (this.closed) return;
    this.closed = true;
    let error: unknown;
    let clean = false;
    let release: (() => Promise<void>) | undefined;
    try {
      release = await acquireLock(`${this.recordPath}.lock`, this.deps);
      const latest = await readRunRecord(this.recordPath);
      if (latest?.cleanup_complete) {
        clean = true;
      } else {
        const record = latest ?? this.record;
        try {
          await stopEngineRecord(record, this.deps);
          if (record.profile === "disposable") {
            const owned = record.container_name
              ? await inspectOwnedContainer(record.container_name, record.run_id, this.docker)
              : undefined;
            if (this.fixture && (!owned || owned.id === this.fixture.id)) {
              await this.fixture.dispose();
              this.fixture = undefined;
            } else if (record.container_name) {
              await removeOwnedContainer(
                record.container_name,
                record.run_id,
                this.docker,
                this.deps,
              );
            }
            if (record.fixture_directory) {
              await rm(record.fixture_directory, { recursive: true, force: true });
            }
          } else {
            await this.cleanupExisting(record);
          }
        } catch (caught) {
          error = caught;
        }
        record.cleanup_attempts = (record.cleanup_attempts ?? 0) + 1;
        record.cleanup_complete = error === undefined;
        record.phase = "cleaned";
        this.record = record;
        await this.writeRecord();
        clean = error === undefined;
      }
    } catch (caught) {
      error = caught;
    } finally {
      await release?.().catch(() => undefined);
      this.restoreSignalHandlers();
    }
    if (clean) {
      await this.reapWatchdog();
      if (this.recordDirectoryOwned) {
        await rm(dirname(this.recordPath), { recursive: true, force: true });
      }
    }
    if (error !== undefined) throw error;
  }
}

export function createLiveRun(options: HarnessOptions = {}): {
  start(): Promise<LiveEngine | undefined>;
  readonly engine: LiveEngine;
  readonly harness: LiveHarness | undefined;
  skipIfUnavailable(context: SkipContext): void;
  close(): Promise<void>;
} {
  let harness: LiveHarness | undefined;
  let engine: LiveEngine | undefined;
  let prerequisite: string | undefined;
  return {
    async start() {
      if (prerequisite) return undefined;
      harness = new LiveHarness(options);
      try {
        engine = await harness.start();
        return engine;
      } catch (error) {
        if (error instanceof LivePrerequisiteError) {
          prerequisite = error.reason;
          return undefined;
        }
        throw error;
      }
    },
    get engine() {
      if (!engine) throw new Error("live engine is not available");
      return engine;
    },
    get harness() {
      return harness;
    },
    skipIfUnavailable(context: SkipContext) {
      if (prerequisite !== undefined) {
        skipOrFail(context, prerequisite, harness?.env ?? process.env);
      }
    },
    async close() {
      await harness?.close();
    },
  };
}

export async function withLiveEngine<T>(
  context: SkipContext,
  run: (engine: LiveEngine) => Promise<T>,
  options: HarnessOptions = {},
): Promise<T> {
  const harness = new LiveHarness(options);
  let engine: LiveEngine;
  try {
    engine = await harness.start();
  } catch (error) {
    if (error instanceof LivePrerequisiteError) {
      skipOrFail(context, error.reason, harness.env);
    }
    throw error;
  }
  let result: T | undefined;
  let failure: unknown;
  try {
    result = await run(engine);
  } catch (error) {
    failure = error;
  }
  try {
    await harness.close();
  } catch (cleanupError) {
    if (failure !== undefined) {
      throw new AggregateError([failure, cleanupError], "live test and cleanup failed");
    }
    throw cleanupError;
  }
  if (failure !== undefined) throw failure;
  return result as T;
}

export async function watchdogMain(
  recordPath: string,
  parentPid: number,
  deps: HarnessDeps = defaultDeps,
  env: HarnessEnv = process.env,
): Promise<number> {
  const dockerOptions: FixtureOptions = {
    command: { executable: env[DOCKER_ENV] || "docker", prefixArgs: [] },
  };
  const docker = new DockerCommands(dockerOptions);
  while (true) {
    const record = await readRunRecord(recordPath);
    if (!record || record.cleanup_complete) return 0;
    if (!(await deps.processAlive(parentPid))) break;
    await deps.sleep(WATCHDOG_POLL_MS);
  }
  let release: (() => Promise<void>) | undefined;
  let record: LiveRunRecord | undefined;
  let clean = false;
  try {
    release = await acquireLock(`${recordPath}.lock`, deps);
    record = await readRunRecord(recordPath);
    if (!record || record.cleanup_complete) return 0;
    try {
      await cleanupRecord(record, { env, deps, docker });
      clean = true;
    } catch {
      clean = false;
    }
    record.cleanup_attempts = (record.cleanup_attempts ?? 0) + 1;
    record.cleanup_complete = clean;
    await writeRunRecord(recordPath, record);
  } catch {
    return 1;
  } finally {
    await release?.().catch(() => undefined);
  }
  if (clean && record?.record_directory_owned) {
    await rm(dirname(recordPath), { recursive: true, force: true });
  }
  return clean ? 0 : 1;
}

export {
  LiveIsolationError,
  ENGINE_CONSUMER_PREFIX,
  ENGINE_STREAM_NAMES,
  engineResources,
};
