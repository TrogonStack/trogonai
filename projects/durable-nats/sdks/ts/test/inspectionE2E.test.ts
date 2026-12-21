import { afterAll, beforeAll, beforeEach, describe, expect, it } from "vitest";
import { execFileSync } from "node:child_process";
import { z } from "zod";
import {
  Client,
  type Handle,
  NatsNetwork,
  defaultCodec,
  type RunInspection,
} from "../src/index.ts";
import { createLiveRun } from "./helpers/liveHarness.ts";

const E2E = process.env["DURABLE_NATS_E2E"] === "1";
const head = { corrId: "", version: "" };
const cliInspectionSchema = z
  .object({
    root: z.object({ id: z.string(), state: z.string() }).passthrough(),
    observedAt: z.number(),
    reason: z
      .object({
        kind: z.string(),
        action: z.string(),
        authority: z.string(),
        detail: z.string(),
      })
      .passthrough(),
    observations: z
      .object({
        children: z.array(z.unknown()),
        timers: z.array(z.unknown()),
        waits: z.array(z.unknown()),
        inflight: z.array(z.unknown()),
      })
      .passthrough(),
    missingEvidence: z.array(z.string()),
    truncated: z.boolean(),
  })
  .passthrough();

describe.skipIf(!E2E)("run inspection parity", () => {
  const live = createLiveRun();
  let network: NatsNetwork | undefined;
  let natsUrl = "";
  let binary = "";
  let client: Client;
  const origin = `inspect-${Date.now()}`;

  beforeAll(async () => {
    const engine = await live.start();
    if (!engine) return;
    natsUrl = engine.natsUrl;
    binary = engine.binary;
    network = await NatsNetwork.connect({ url: natsUrl }, origin);
    client = await Client.connect({ natsUrl, httpUrl: engine.httpUrl, group: origin });
  }, 120_000);

  beforeEach((context) => live.skipIfUnavailable(context));

  afterAll(async () => {
    await client?.close();
    await network?.close();
    await live.close();
  });

  async function create(
    id: string,
    tags: Record<string, string>,
    timeoutAt = Date.now() + 600_000,
  ): Promise<Handle<unknown>> {
    return client.promises.create(id, { timeoutAt, tags, param: [] });
  }

  function cliInspect(id: string): RunInspection {
    const stdout = execFileSync(
      binary,
      ["promises", "inspect", id, "--nats-url", natsUrl, "--origin", origin, "--json"],
      { encoding: "utf8" },
    );
    return cliInspectionSchema.parse(JSON.parse(stdout)) as unknown as RunInspection;
  }

  async function expectParity(handle: Handle<unknown>): Promise<RunInspection> {
    const sdk = await handle.inspect();
    const cli = cliInspect(handle.id);
    expect(cli.reason).toEqual(sdk.reason);
    expect(cli.root).toEqual(sdk.root);
    expect(cli.missingEvidence).toEqual(sdk.missingEvidence);
    return sdk;
  }

  it("agrees for timer, approval, missing registration, interrupted charge and terminal runs", async () => {
    const timerRun = await create("timer-run", { "workflow:fn": "wf" });
    await create(
      "timer-run/0",
      { "workflow:timer": "true", "workflow:parent": "timer-run" },
      Date.now() + 120_000,
    );
    const timer = await expectParity(timerRun);
    expect(timer.reason).toMatchObject({ kind: "timer", timerId: "timer-run/0" });

    const approvalRun = await create("approval-run", {
      "workflow:fn": "wf",
      "workflow:target": "nats://workers.orders",
    });
    await create("approval-7", { "workflow:external": "true" });
    await network!.send({
      kind: "promise.register_callback",
      head,
      data: { awaiter: "approval-run", awaited: "approval-7" },
    });
    const approval = await expectParity(approvalRun);
    expect(approval.reason).toMatchObject({
      kind: "approval",
      waitId: "approval-7",
      authority: "authoritative",
    });

    const unregisteredRun = await create("unregistered-run", {
      "workflow:fn": "wf",
      "workflow:target": "nats://workers.orders",
    });
    await expect(unregisteredRun.result({ timeoutMs: 100 })).rejects.toThrow(/timed out/i);
    const unregistered = await expectParity(unregisteredRun);
    expect(unregistered.root.state).toBe("pending");
    expect(unregistered.reason).toMatchObject({ kind: "unknown", action: "check_workers" });
    expect(unregistered.missingEvidence).toContain("worker registration and capacity");

    const chargeRun = await create("charge-run", { "workflow:fn": "wf" });
    await create("charge-run/0", {
      "workflow:fn": "charge",
      "workflow:parent": "charge-run",
    });
    await create("charge-run/0/inflight/0", {
      "workflow:marker": "inflight",
      "workflow:parent": "charge-run",
    });
    const charge = await expectParity(chargeRun);
    expect(charge.reason).toMatchObject({
      kind: "interrupted",
      childId: "charge-run/0",
      authority: "unknown",
    });

    const terminalRun = await create("terminal-run", { "workflow:fn": "wf" });
    await network!.send({
      kind: "promise.settle",
      head,
      data: {
        id: "terminal-run",
        state: "resolved",
        value: defaultCodec.encode("done"),
      },
    });
    const terminal = await expectParity(terminalRun);
    expect(terminal.reason).toMatchObject({
      kind: "terminal",
      outcome: "resolved",
      authority: "authoritative",
    });
  }, 120_000);
});
