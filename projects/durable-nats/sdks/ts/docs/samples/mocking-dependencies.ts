/**
 * Mirrors docs/testing.md § "Mocking dependencies".
 * Run: node --experimental-transform-types docs/samples/mocking-dependencies.ts
 */
import assert from "node:assert/strict";
import { Client } from "@durable-nats/sdk";

const client = Client.local({ group: "di-test" });

const mockDb = {
  find: async (id: string) => ({ id, name: "Alice" }),
};

client.register("fetchUser", async (_ctx, userId: unknown) => {
  return mockDb.find(userId as string);
});

const handle = await client.workflows.start("fetch-alice", "fetchUser", ["alice"]);
const result = await handle.result();

assert.deepEqual(result, { id: "alice", name: "Alice" });
process.stdout.write(`mocking-dependencies sample passed: ${JSON.stringify(result)}\n`);
await client.close();
