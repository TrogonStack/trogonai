import { describe, it, expect } from "vitest";
import { withLiveEngine } from "./helpers/liveHarness.ts";
import { ConnectNetwork } from "../src/connectNetwork.js";
import { Context } from "../src/context.js";
import { FunctionRegistry } from "../src/registry.js";
import { defaultCodec } from "../src/codec.js";
import { replayPending } from "../src/replayPending.js";
import type { DurablePromise, Tags } from "../src/wire.js";

const E2E = process.env["DURABLE_NATS_E2E"] === "1";
const head = { corrId: "", version: "" };

describe.skipIf(!E2E)("promise.search and replayPending over Connect-RPC", () => {
  it(
    "filters by state and tag, pages by cursor, and replays pending runs",
    async (context) => {
      await withLiveEngine(context, async (engine) => {
        const network = new ConnectNetwork(engine.natsUrl, engine.httpUrl, "live-search");
        try {
          const create = async (id: string, tags: Tags): Promise<void> => {
            await network.send({
              kind: "promise.create",
              head,
              data: { id, timeoutAt: Date.now() + 600_000, param: defaultCodec.encode([]), tags },
            });
          };
          const search = async (data: Record<string, unknown>) => {
            const resp = await network.send<Record<string, unknown>, { promises: DurablePromise[]; cursor?: string }>({
              kind: "promise.search",
              head,
              data,
            });
            return resp.data;
          };
          const idsOf = (promises: DurablePromise[]): string[] => promises.map((p) => p.id);

          for (const [id, fn, tenant] of [
            ["run-0", "wf", "x"],
            ["run-1", "wf", "y"],
            ["run-2", "wf", "x"],
            ["run-3", "wf", "y"],
            ["run-4", "wf", "x"],
            ["quiet-0", "quiet", "x"],
          ] as const) {
            await create(id, { "workflow:fn": fn, tenant });
          }
          await create("run-0/0", { "workflow:fn": "wf", "workflow:parent": "run-0", tenant: "x" });
          await network.send({
            kind: "promise.settle",
            head,
            data: { id: "run-4", state: "resolved", value: defaultCodec.encode("done") },
          });

          const pending = await search({ state: "pending", tags: { "workflow:fn": "wf" } });
          expect(idsOf(pending.promises)).toEqual(["run-0", "run-0/0", "run-1", "run-2", "run-3"]);
          expect(pending.cursor).toBeUndefined();

          const resolved = await search({ state: "resolved" });
          expect(idsOf(resolved.promises)).toEqual(["run-4"]);

          const byTag = await search({ state: "pending", tags: { "workflow:fn": "wf", tenant: "y" } });
          expect(idsOf(byTag.promises)).toEqual(["run-1", "run-3"]);

          const seen: string[] = [];
          let cursor: string | undefined;
          let pages = 0;
          do {
            const page = await search({
              state: "pending",
              tags: { "workflow:fn": "wf" },
              limit: 2,
              ...(cursor !== undefined ? { cursor } : {}),
            });
            expect(page.promises.length).toBeLessThanOrEqual(2);
            seen.push(...idsOf(page.promises));
            pages++;
            cursor = page.cursor;
          } while (cursor !== undefined);
          expect(seen).toEqual(["run-0", "run-0/0", "run-1", "run-2", "run-3"]);
          expect(pages).toBe(3);

          const registry = new FunctionRegistry();
          registry.register("wf", function* () {
            return "done";
          } as never);
          registry.register("quiet", function* () {
            return "done";
          } as never);

          const safe = await replayPending({ network, registry, fnName: "wf", pageSize: 2 });
          expect(safe.runs.map((r) => r.rootId)).toEqual(["run-0", "run-1", "run-2", "run-3"]);
          expect(safe.counts.completed).toBe(4);
          expect(safe.safeToDeploy).toBe(true);

          const quiet = await replayPending({ network, registry, fnName: "quiet" });
          expect(quiet.counts.completed).toBe(1);
          expect(quiet.safeToDeploy).toBe(true);

          const effectful = new FunctionRegistry();
          effectful.register("wf", function* (ctx: Context) {
            yield* ctx.step(async () => "a");
            return "done";
          } as never);
          const unsafe = await replayPending({ network, registry: effectful, fnName: "wf" });
          expect(unsafe.safeToDeploy).toBe(false);
          expect(unsafe.counts["new-effect"]).toBe(4);
        } finally {
          await network.close();
        }
      });
    },
    120_000,
  );
});
