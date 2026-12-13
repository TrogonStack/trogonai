import { afterEach, describe, expect, it } from "vitest";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { FixtureError, NatsFixture, cleanupFixture } from "./helpers/natsFixture.ts";

const OWNED = "a".repeat(64);
const FOREIGN = "b".repeat(64);
const directories: string[] = [];

afterEach(async () => {
  await Promise.all(directories.splice(0).map((directory) => rm(directory, { recursive: true, force: true })));
});

async function harness(config: Record<string, unknown> = {}) {
  const directory = await mkdtemp(join(tmpdir(), "nats-fixture-contract-"));
  directories.push(directory);
  const statePath = join(directory, "state.json");
  await writeFile(statePath, JSON.stringify({
    resources: { [FOREIGN]: { name: "occupied-name", running: true } }, calls: [], ...config,
  }));
  const read = async () => JSON.parse(await readFile(statePath, "utf8")) as {
    resources: Record<string, { name: string; running: boolean }>;
    calls: { stage: string; target: string; pid: number }[];
  };
  const options = {
    command: {
      executable: process.execPath,
      prefixArgs: [fileURLToPath(new URL("./fixtures/fakeDocker.mjs", import.meta.url)), statePath],
    },
    cleanupTimeoutMs: 5_000,
    receiptRoot: directory,
  };
  return { options, read, start: (overrides = {}) => NatsFixture.start({ name: "occupied-name", port: 33_000 }, { ...options, ...overrides }) };
}

describe("owned NATS fixture lifecycle through a real CLI process", () => {
  it("mutates only the captured ID and shares one disposal across callers", async () => {
    const h = await harness();
    const fixture = await h.start();
    expect(fixture.id).toBe(OWNED);
    const first = fixture.dispose();
    expect(fixture.dispose()).toBe(first);
    expect((await first).absent).toBe(true);
    const stored = await h.read();
    expect(stored.resources[FOREIGN]).toEqual({ name: "occupied-name", running: true });
    expect(stored.resources[OWNED]).toBeUndefined();
    expect(stored.calls.filter((call) => call.stage === "rm")).toEqual([
      expect.objectContaining({ target: OWNED }),
    ]);
    expect(stored.calls.filter((call) => call.stage !== "create").every((call) => call.target === OWNED)).toBe(true);
  });

  it("awaits slow removal without blocking the event loop", async () => {
    const h = await harness({ delays: { rm: 500 } });
    const fixture = await h.start();
    let yielded = false;
    const timer = setTimeout(() => { yielded = true; }, 25);
    const closing = fixture.dispose();
    await new Promise((resolve) => setTimeout(resolve, 75));
    expect(yielded).toBe(true);
    expect((await h.read()).resources[OWNED]).toBeDefined();
    expect((await closing).absent).toBe(true);
    clearTimeout(timer);
  });

  it("removes an owned container after a failed start", async () => {
    const h = await harness({ failures: { start: "start refused" } });
    await expect(h.start()).rejects.toThrow("startup failed");
    const stored = await h.read();
    expect(stored.resources[OWNED]).toBeUndefined();
    expect(stored.resources[FOREIGN]).toBeDefined();
    expect(stored.calls.filter((call) => call.stage === "rm")).toHaveLength(1);
  });

  it("recovers custody from the cidfile when create acknowledgement fails", async () => {
    const h = await harness({ failAfterCid: true });
    await expect(h.start()).rejects.toThrow("startup failed");
    expect((await h.read()).resources[OWNED]).toBeUndefined();
  });

  it("recovers a valid create acknowledgement when the cidfile is malformed", async () => {
    const h = await harness({ malformedCid: true });
    await expect(h.start()).rejects.toThrow("startup failed");
    expect((await h.read()).resources[OWNED]).toBeUndefined();
    expect((await h.read()).resources[FOREIGN]).toBeDefined();
  });

  it("recovers ownership when creation is cancelled before the cidfile is written", async () => {
    const h = await harness({ delayBeforeCidMs: 10_000, ignoreTerm: ["create"] });
    await expect(h.start({ startupTimeoutMs: 1_500 })).rejects.toThrow("startup failed");
    expect((await h.read()).calls[0]?.stage).toBe("create");
    expect((await h.read()).resources[OWNED]).toBeUndefined();
    expect((await h.read()).resources[FOREIGN]).toBeDefined();
  });

  it("does not grant foreign custody when valid create proofs conflict", async () => {
    const h = await harness({ foreignCid: true });
    await expect(h.start()).rejects.toThrow("startup failed");
    expect((await h.read()).resources[FOREIGN]).toBeDefined();
    expect((await h.read()).calls.filter((call) => ["stop", "rm"].includes(call.stage)).every((call) => call.target !== FOREIGN)).toBe(true);
  });

  it("refuses a foreign name collision without pre-deleting it", async () => {
    const h = await harness({ enforceUniqueName: true });
    await expect(h.start()).rejects.toThrow("startup failed");
    expect((await h.read()).resources[FOREIGN]).toEqual({ name: "occupied-name", running: true });
    expect((await h.read()).calls.filter((call) => ["stop", "rm"].includes(call.stage))).toEqual([]);
  });

  it("preserves unresolved custody instead of deleting its only receipt", async () => {
    const h = await harness({ malformedCid: true, malformedAck: true, failures: { ps: "recovery unavailable" } });
    let error: AggregateError | undefined;
    try { await h.start(); } catch (cause) { error = cause as AggregateError; }
    expect(error).toBeInstanceOf(AggregateError);
    const custody = (error!.errors[0] as FixtureError).custody!;
    const receipt = JSON.parse(await readFile(join(custody.directory, "custody.json"), "utf8"));
    expect(receipt.phase).toBe("unresolved");
    expect(receipt.owner).toBe(custody.owner);
    expect((await h.read()).resources[OWNED]).toBeDefined();
    expect((await h.read()).resources[FOREIGN]).toBeDefined();
    expect((await h.read()).calls.filter((call) => ["stop", "rm"].includes(call.stage))).toEqual([]);
  });

  it("uses removal after stop failure but still reports the failed stage", async () => {
    const h = await harness({ failures: { stop: "stop refused" } });
    const fixture = await h.start();
    await expect(fixture.dispose()).rejects.toThrow("graceful stop failed");
    const stored = await h.read();
    expect(stored.resources[OWNED]).toBeUndefined();
    expect(stored.calls.filter((call) => call.stage === "rm")).toHaveLength(1);
  });

  it("rejects an unknown inspection failure even after removal", async () => {
    const h = await harness({ failures: { inspect: "permission denied" } });
    const fixture = await h.start();
    await expect(fixture.dispose()).rejects.toThrow("absence");
  });

  it("does not infer owned absence from another container's missing response", async () => {
    const h = await harness({ keepAfterRemove: true, inspectForeignMissing: true });
    const fixture = await h.start();
    await expect(fixture.dispose()).rejects.toThrow("absence");
    expect((await h.read()).resources[OWNED]).toBeDefined();
  });

  it("cancels and reaps an unresponsive CLI within one cleanup budget", async () => {
    const h = await harness({ delays: { stop: 10_000 }, ignoreTerm: ["stop"] });
    const fixture = await h.start({ cleanupTimeoutMs: 1_500 });
    const started = performance.now();
    let error: unknown;
    try { await fixture.dispose(); } catch (cause) { error = cause; }
    expect(error).toBeInstanceOf(FixtureError);
    expect(performance.now() - started).toBeLessThan(2_500);
    const result = (error as FixtureError).commands.find((command) => command.stage === "stop")!;
    expect(result.timedOut).toBe(true);
    expect(result.signal).toBe("SIGKILL");
    expect(result.pid).not.toBeNull();
    expect(() => process.kill(result.pid!, 0)).toThrow();
    const removal = (error as FixtureError).commands.filter((command) => command.stage === "remove");
    expect(removal).toHaveLength(1);
    expect(removal[0]!.target).toBe(OWNED);
    expect(removal[0]!.pid).not.toBeNull();
    expect(() => process.kill(removal[0]!.pid!, 0)).toThrow();
    if (!(error as FixtureError).absenceConfirmed) {
      const receipt = JSON.parse(await readFile(join((error as FixtureError).custody!.directory, "custody.json"), "utf8"));
      expect(receipt.phase).toBe("cleanup-failed");
      expect(receipt.id).toBe(OWNED);
    } else {
      expect((await h.read()).resources[OWNED]).toBeUndefined();
    }
    expect((await h.read()).resources[FOREIGN]).toBeDefined();
  });

  it("never reports successful cleanup when removal leaves a container present", async () => {
    const h = await harness({ keepAfterRemove: true });
    const fixture = await h.start({ cleanupTimeoutMs: 2_000 });
    await expect(fixture.dispose()).rejects.toThrow("absence");
    expect((await h.read()).resources[OWNED]).toBeDefined();
  });

  it("bounds command output and still retires known custody", async () => {
    const h = await harness({ outputBytes: 200_000 });
    await expect(h.start({ maxOutputBytes: 1_024 })).rejects.toThrow("startup failed");
    expect((await h.read()).resources[OWNED]).toBeUndefined();
  });

  it("cleans its owned container even when a connection closer fails", async () => {
    const h = await harness();
    const fixture = await h.start();
    await expect(cleanupFixture({ container: fixture, connections: [async () => { throw new Error("close failed"); }] })).rejects.toThrow("fixture cleanup failed");
    expect((await h.read()).resources[OWNED]).toBeUndefined();
  });
});
