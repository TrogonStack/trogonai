import assert from "node:assert/strict";
import { fork } from "node:child_process";
import { once } from "node:events";
import { Client } from "@durable-nats/sdk";
import { z } from "zod";
import { connection, type Connection } from "../../docs/samples/actor-demo.ts";
import { sessionWorker } from "./session-agent.ts";

const event = z.enum(["request", "prepare", "stream", "command"]);
export type Event = z.infer<typeof event>;

// A fixed local command with a separate acknowledgement. Never run model-provided code.
async function printer() {
  const lostParent = () => process.exit(1);
  process.once("disconnect", lostParent);
  const release = once(process, "message");
  process.stdout.write("Printer    Spooling label for order A17.\n");
  process.send!("spooling");
  z.literal("finish").parse((await release)[0]);
  process.off("disconnect", lostParent);
  process.send!("PRINTED");
  process.disconnect();
}

export async function print(signal: AbortSignal, interrupt: boolean): Promise<"PRINTED"> {
  const child = fork(import.meta.filename, ["printer"], { execArgv: [], signal, timeout: 15_000 });
  const exit = once(child, "exit");
  try {
    const [ready] = await Promise.race([once(child, "message"), exit]);
    assert.equal(ready, "spooling");
    if (interrupt) {
      child.kill("SIGKILL");
      assert.deepEqual(await exit, [null, "SIGKILL"]);
      return pause("command");
    }
    const receipt = once(child, "message");
    child.send("finish");
    const [result] = await Promise.race([receipt, exit]);
    assert.deepEqual(await exit, [0, null]);
    return z.literal("PRINTED").parse(result);
  } finally {
    if (child.exitCode === null && child.signalCode === null) child.kill();
    await exit;
  }
}

function pause(reason: "stream" | "command") {
  process.send!(reason);
  return new Promise<never>(() => {});
}

async function worker() {
  process.once("disconnect", () => process.exit(1));
  const [settings] = await once(process, "message");
  const client = await Client.connect(connection.parse(settings));
  try {
    const attempt = await sessionWorker(client, {
      request() { process.send!("request"); },
      prepare() { process.send!("prepare"); },
      streaming: () => pause("stream"),
      print: signal => print(signal, true),
    }).runOnce();
    throw new Error(`Worker stopped before the expected interruption (${attempt?.status})`);
  } finally {
    await client.close();
  }
}

export async function interrupt(settings: Connection, reason: "stream" | "command", snapshot: () => Promise<void>) {
  const child = fork(import.meta.filename, ["worker"], { execArgv: [], timeout: 90_000 });
  const exit = once(child, "exit");
  const events: Event[] = [];
  try {
    const paused = new Promise<void>(resolve => {
      child.on("message", item => {
        events.push(event.parse(item));
        if (item === "stream" || item === "command") resolve();
      });
    });
    child.send(settings);
    await Promise.race([paused, exit]);
    assert.deepEqual(events, reason === "stream" ? ["request", "stream"] : ["request", "prepare", "command"]);
    await snapshot();
  } finally {
    child.kill("SIGKILL");
    await exit;
  }
  assert.deepEqual(await exit, [null, "SIGKILL"]);
  return events;
}

if (import.meta.main) {
  if (process.argv[2] === "printer") await printer();
  else await worker();
}
