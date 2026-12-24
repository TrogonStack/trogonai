import { expect, it } from "vitest";
import { inspectRetained } from "../src/inspection.ts";
import type { DurablePromise } from "../src/wire.ts";

it("attributes an approval only to runs that have a recorded wait path", () => {
  const promises = new Map<string, DurablePromise>();
  const callbacks = new Map<string, string[]>();
  function add(id: string, tags: Record<string, string>) {
    promises.set(id, { id, tags, state: "pending", param: {}, value: {}, createdAt: 0, timeoutAt: 10000 });
  }
  for (const id of ["order", "order.december", "fulfillment"]) add(id, { "workflow:target": "warehouse" });
  for (const id of ["confirm-december", "order/0"]) add(id, { "workflow:external": "true" });
  callbacks.set("fulfillment", ["order.december"]);
  callbacks.set("confirm-december", ["order.december", "fulfillment"]);
  const source = { get: (id: string) => promises.get(id), callbacks, taskState: () => undefined };
  const inspect = (rootId: string) => inspectRetained({ source, rootId, observedAt: 1000 })!;

  expect(inspect("order").observations.waits).toEqual([]);
  expect(inspect("order").reason.waitId).toBeUndefined();
  const related = inspect("order.december");
  expect(related.reason.waitId).toBe("confirm-december");
  expect(related.reason.waitIds).toEqual(["confirm-december"]);
  expect(related.observations.waits.map((wait) => wait.awaiter)).toEqual(["fulfillment", "order.december"]);

  callbacks.set("order.december", ["fulfillment"]);
  expect(inspect("order.december").observations.waits).toHaveLength(2);
});
