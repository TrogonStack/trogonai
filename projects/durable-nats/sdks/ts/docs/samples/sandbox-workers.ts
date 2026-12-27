import assert from "node:assert/strict";
import { once } from "node:events";
import { type Client, object } from "@durable-nats/sdk";
import { z } from "zod";
import { withDemo } from "./actor-demo.ts";
import { findings, type Storage, suite, tests, workspace } from "./sandbox-container.ts";

const plan = z.object({ unit: tests, integration: tests });
const report = z.object({ suite, summary: z.string() });
const board = object({
  name: "release",
  initialState: { pending: [] as string[], reports: [] as string[] },
  handlers: {},
  views: { snapshot: ctx => ctx.state },
});

function coordinator(client: Client) {
  return client.actorWorker(board.name, board.initialState)
    .register("review", async (ctx, input) => {
      const jobs = plan.parse(input);
      if (ctx.checkpointIndex === 0) {
        ctx.state.pending = [...suite.options];
        await ctx.checkpoint("assigned", {
          messages: suite.options.map(key => ({
            messageId: `${ctx.key}-check-${key}`,
            targetName: "check", targetKey: key,
            payload: { release: ctx.key, tests: jobs[key] },
          })),
        });
      }
      return ctx.state.pending;
    })
    .register("message", (ctx, input) => {
      const { suite, summary } = report.parse(input);
      assert(ctx.state.pending.includes(suite));
      ctx.state.pending = ctx.state.pending.filter(key => key !== suite);
      ctx.state.reports.push(summary);
      return ctx.state.reports;
    });
}

type Workspace = ReturnType<typeof workspace>;
type Workspaces = Record<z.infer<typeof suite>, Workspace>;
type Sandbox = Awaited<ReturnType<Workspace["start"]>>;
type AfterAnalysis = (key: z.infer<typeof suite>, box: Sandbox) => Promise<void>;

function worker(client: Client, spaces: Workspaces, afterAnalysis: AfterAnalysis) {
  return client.actorWorker("check", null).register("message", async (ctx, input) => {
    const job = z.object({ release: z.string(), tests }).parse(input);
    const key = suite.parse(ctx.key);
    if (ctx.checkpointIndex === 2) return report.parse(ctx.progress);

    const space = spaces[key];
    await using box = await space.start();
    const fresh = ctx.checkpointIndex === 0;
    if (fresh) {
      await ctx.checkpoint(await box.analyze(key, job.tests));
      await afterAnalysis(key, box);
    }

    const saved = findings.parse(ctx.progress);
    assert.equal(saved.suite, key);
    const { local, summary } = await box.summarize(saved);
    assert.equal(local, fresh || space.storage === "volume");
    const result = report.parse({ suite: key, summary });
    await ctx.checkpoint(result, {
      messages: [{
        messageId: `${ctx.invocationId}-report`,
        targetName: board.name, targetKey: job.release, payload: result,
      }],
    });
    return result;
  });
}

function show(line: string) {
  process.stdout.write(line + "\n");
}

async function run(client: Client, storage: Storage) {
  await using unit = workspace(storage);
  await using integration = workspace(storage);
  const spaces = { unit, integration };
  const release = client.actor(board.name, storage);
  const view = client.object(board, storage);
  const manager = coordinator(client);
  const jobs = {
    unit: [{ name: "rounding", passed: false }, { name: "totals", passed: true }],
    integration: [{ name: "checkout", passed: true }],
  };
  const start = () => release.submit("review", jobs, { invocationId: `review-${storage}` });
  await start();
  assert.deepEqual((await manager.runOnce())?.result, ["unit", "integration"]);
  show(`Release      Assigned unit and integration checks with separate ${storage} workspaces.`);

  // Wait until both containers have written their findings before killing one.
  const peerReady = new AbortController();
  const unitDown = new AbortController();
  const stopped = new AbortController();
  const signal = AbortSignal.any([stopped.signal, AbortSignal.timeout(180_000)]);
  async function waitFor(event: AbortSignal) {
    if (!event.aborted) await once(event, "abort", { signal });
  }
  const failUnit: AfterAnalysis = async (key, box) => {
    if (key === "unit") {
      await waitFor(peerReady.signal);
      await box.kill();
      show("Unit         Killed the sandbox after saving its findings.");
      unitDown.abort();
      return; // The next Docker exec fails and the SDK requeues the invocation.
    }
    peerReady.abort();
    await waitFor(unitDown.signal);
  };
  // Release a waiting peer on early failure and let both disposers finish.
  const firstAttempt = () => worker(client, spaces, failUnit).runOnce().finally(() => stopped.abort());
  const settled = await Promise.allSettled([firstAttempt(), firstAttempt()]);
  const attempts = settled.map(outcome => {
    if (outcome.status === "rejected") throw outcome.reason;
    return outcome.value;
  });
  assert(unitDown.signal.aborted, "Both sandboxes must reach the checkpoint");
  assert.equal(attempts.find(a => a?.key === "unit")?.status, "queued");
  assert.equal(attempts.find(a => a?.key === "integration")?.status, "succeeded");
  assert.equal((await manager.runOnce())?.status, "succeeded");
  const partial = ["integration: all passed"];
  assert.deepEqual(await view.view("snapshot"), { pending: ["unit"], reports: partial });
  show("Integration  Reported all tests passed while unit was down.");

  const replacement = worker(client, spaces, async () => assert.fail("Repeated analysis"));
  const recovered = await replacement.runOnce();
  assert.equal(recovered?.key, "unit");
  assert.equal(recovered.attempt, 2);
  assert.equal(recovered.status, "succeeded");
  show(storage === "volume"
    ? "Unit         Replacement found the original marker and verified the file against the checkpoint."
    : "Unit         Replacement had no file and recovered the rounding failure from the checkpoint.");
  const reports = [...partial, "unit: rounding"];
  assert.deepEqual((await manager.runOnce())?.result, reports);
  assert.deepEqual(await view.view("snapshot"), { pending: [], reports });

  assert.equal((await start()).status, "succeeded");
  assert.equal(await manager.runOnce(), undefined);
  assert.equal(await replacement.runOnce(), undefined);
  show("Verified     Two reports, one retry, no work left after resubmission.");
}

await withDemo(async client => {
  await run(client, "tmpfs");
  await run(client, "volume");
});
