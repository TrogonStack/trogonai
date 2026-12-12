/**
 * Live engine discovery and worker admission.
 *
 * Enable with: DURABLE_NATS_E2E=1 pnpm exec vitest run test/engineDiscoveryE2E.test.ts
 *
 * Requirements:
 *   - Docker available.
 *   - ../../../target/debug/durable-nats binary.
 */

import { afterAll, beforeAll, beforeEach, describe, expect, it } from "vitest";
import {
  Client,
  ENGINE_INFO_CAPABILITY,
  ENGINE_INFO_SCOPE,
  EngineIncompatibleError,
  Worker,
} from "../src/index.js";
import { createLiveRun, type LiveEngine } from "./helpers/liveHarness.ts";

const E2E = process.env["DURABLE_NATS_E2E"] === "1";

describe.skipIf(!E2E)("engine discovery and admission e2e", () => {
  const live = createLiveRun();
  let client: Client | undefined;
  let natsUrl = "";
  const group = `discovery-${Date.now()}`;
  const workerStops = new Set<() => Promise<void>>();

  beforeAll(async () => {
    const engine = await live.start();
    if (!engine) return;
    natsUrl = engine.natsUrl;
    client = await Client.connect({
      natsUrl,
      httpUrl: engine.httpUrl,
      group,
    });
  }, 120_000);

  beforeEach((context) => live.skipIfUnavailable(context));

  afterAll(async () => {
    for (const stop of workerStops) await stop();
    await client?.close();
    await live.close();
  });

  it("discovers one instance over both transports, admits a gated worker, and refuses a missing capability", async () => {
    const connectInfo = await client!.engineInfo({ retry: false });
    const natsInfo = await client!.engineInfo({ transport: "nats", retry: false });

    expect(natsInfo).toEqual(connectInfo);
    expect(connectInfo.scope).toBe(ENGINE_INFO_SCOPE);
    expect(connectInfo.capabilities).toContain(ENGINE_INFO_CAPABILITY);

    const gated = await Worker.connect({
      url: natsUrl,
      group,
      pid: "gated-worker",
      requiredCapabilities: [ENGINE_INFO_CAPABILITY],
      optionalCapabilities: ["engine.recovery.v1"],
      discoveryRetry: false,
    });
    const stopGated = async (): Promise<void> => {
      workerStops.delete(stopGated);
      await gated.stop();
    };
    workerStops.add(stopGated);
    gated.register("double", async (_ctx, value) => (value as number) * 2);
    await gated.start();
    expect(gated.engineInfo).toEqual(connectInfo);

    const handle = await client!.workflows.start(
      `discovery-${Date.now()}`,
      "double",
      [21],
    );
    await expect(handle.result({ timeoutMs: 30_000 })).resolves.toBe(42);
    await stopGated();

    const refused = await Worker.connect({
      url: natsUrl,
      group,
      pid: "refused-worker",
      requiredCapabilities: ["engine.recovery.v1"],
      discoveryRetry: false,
    });
    const stopRefused = async (): Promise<void> => {
      workerStops.delete(stopRefused);
      await refused.stop();
    };
    workerStops.add(stopRefused);

    const error = await refused.start().catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(EngineIncompatibleError);
    expect((error as EngineIncompatibleError).missingCapabilities).toEqual([
      "engine.recovery.v1",
    ]);
    await stopRefused();
  }, 120_000);
});
