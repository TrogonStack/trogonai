import assert from "node:assert/strict";
import { fork } from "node:child_process";
import { once } from "node:events";
import { setTimeout as delay } from "node:timers/promises";
import { Client } from "@durable-nats/sdk";
import { z } from "zod";
import { connection, type Connection } from "./actor-demo.ts";
import { supportWorker } from "./support-agent.ts";

const payment = z.object({ operationId: z.string(), orderId: z.string() });

// Worker A sends the tool request to the provider in the parent process.
// The parent will stop this worker before replying.
async function firstWorker() {
  process.once("disconnect", () => process.exit(1));
  const [settings] = await once(process, "message");
  const client = await Client.connect(connection.parse(settings));
  try {
    const worker = supportWorker(client, {
      async issueRefund(operationId, orderId) {
        process.send!({ operationId, orderId });
        return new Promise<never>(() => {});
      },
      async lookupRefund() { throw new Error("Worker A should start a fresh turn"); },
    });
    await worker.runOnce();
    throw new Error("Worker A stopped before the refund request");
  } finally {
    await client.close();
  }
}

export async function interruptPayment(
  settings: Connection,
  onCommit: (request: z.infer<typeof payment>) => Promise<void>,
) {
  const worker = fork(import.meta.filename, [], { execArgv: [], timeout: 60_000 });
  const exited = once(worker, "exit");
  try {
    const request = once(worker, "message");
    worker.send(settings);
    const [raw] = await Promise.race([
      request,
      exited.then(() => { throw new Error("Worker exited before calling the payment tool"); }),
    ]);
    await onCommit(payment.parse(raw));
  } finally {
    worker.kill("SIGKILL");
    await exited;
  }
  assert.equal((await exited)[1], "SIGKILL");
}

export async function reclaimPayment(worker: ReturnType<typeof supportWorker>) {
  const deadline = AbortSignal.timeout(30_000);
  for (;;) {
    const recovered = await worker.runOnce(deadline);
    if (recovered) return recovered;
    await delay(100, undefined, { signal: deadline });
  }
}

if (import.meta.main) await firstWorker();
