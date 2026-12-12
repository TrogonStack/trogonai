/**
 * Interop test 4: TypeScript SDK writes, Python SDK reads.
 *
 * Proves that a promise created via the TypeScript SDK is immediately visible
 * when read through the Python SDK. Both exercise the same NATS wire format
 * from different language runtimes.
 *
 * Skipped by default. Enable with:
 *   DURABLE_NATS_E2E=1 pnpm test test/interop.test.ts
 *
 * Requirements:
 *   - Docker available (`docker run` directly).
 *   - `../../../target/debug/durable-nats` binary (build with `cargo build`).
 *   - `uv` on PATH with the Python SDK installed under `sdks/python/`.
 */

import { describe, it, expect } from "vitest";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import path from "node:path";
import { withLiveEngine } from "./helpers/liveHarness.ts";

const E2E = process.env["DURABLE_NATS_E2E"] === "1";

// sdks/python/ directory; uv must be run from here so the venv is picked up.
const PYTHON_SDK_DIR = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../../../sdks/python");

describe.skipIf(!E2E)("cross-SDK interop e2e", () => {
  it("TS SDK creates a promise; Python SDK reads it back", async (context) => {
    await withLiveEngine(context, async (engine) => {
      const { Client } = await import("../src/client.js");

      const origin = "interop-ts";
      const r = await Client.connect({
        natsUrl: engine.natsUrl,
        httpUrl: engine.httpUrl,
        group: origin,
        origin,
      });

      const promiseId = `ts-interop-1-${Date.now()}`;

      try {
        const handle = await r.promises.create(promiseId, {
          timeoutAt: Date.now() + 60_000,
          param: { source: "typescript" },
        });
        expect(handle.id).toBe(promiseId);
      } finally {
        await r.close();
      }

      // Read back the promise using the Python SDK via `uv run python -c ...`
      // This exercises a different language runtime reading the same promise.
      const pythonSnippet = `
import asyncio
from durable_nats_sdk.client import Client

async def main():
    async with await Client.connect("${engine.natsUrl}", "${engine.httpUrl}", group="${origin}") as r:
        p = await r.promises.get("${promiseId}")
        print(p.id, p.state)

asyncio.run(main())
`.trim();

    let pythonOutput: string;
    try {
      const buf = execFileSync(
        "uv",
        ["run", "python", "-c", pythonSnippet],
        {
          cwd: PYTHON_SDK_DIR,
          timeout: 30_000,
          encoding: "utf-8",
        },
      );
      pythonOutput = buf.trim();
    } catch (err: unknown) {
      const e = err as NodeJS.ErrnoException & { stdout?: string; stderr?: string };
      throw new Error(
        `Python SDK read failed:\nstdout: ${e.stdout ?? ""}\nstderr: ${e.stderr ?? ""}\n${e.message}`,
      );
    }

    // Expect output: "<promise_id> pending"
      expect(pythonOutput).toContain(promiseId);
      expect(pythonOutput).toContain("pending");
    });
  }, 120_000);
});
