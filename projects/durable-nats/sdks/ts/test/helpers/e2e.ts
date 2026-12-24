import { connect } from "node:net";
import type { ChildProcess } from "node:child_process";
import { connect as natsConnect } from "@nats-io/transport-node";
import { outputOf } from "./spawnServer.js";

export function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

export async function waitForPort(port: number, server?: ChildProcess): Promise<void> {
  for (let i = 0; i < 600; i++) {
    if (server && server.exitCode !== null) {
      throw new Error(`server exited with code ${server.exitCode} before listening on ${port}:\n${outputOf(server)}`);
    }
    const open = await new Promise<boolean>((resolve) => {
      const socket = connect(port, "127.0.0.1");
      socket.once("connect", () => {
        socket.destroy();
        resolve(true);
      });
      socket.once("error", () => resolve(false));
    });
    if (open) return;
    await sleep(100);
  }
  throw new Error(`nothing listening on ${port}`);
}

export async function waitForJetStream(natsUrl: string): Promise<void> {
  const deadline = Date.now() + 60_000;
  let last: unknown;
  while (Date.now() < deadline) {
    try {
      const nc = await natsConnect({ servers: natsUrl });
      try {
        const reply = await nc.request("$JS.API.INFO", "", { timeout: 2000 });
        if (!("error" in reply.json<Record<string, unknown>>())) return;
      } finally {
        await nc.close();
      }
    } catch (err) {
      last = err;
    }
    await sleep(100);
  }
  throw new Error(`JetStream not ready at ${natsUrl}: ${String(last)}`);
}

export async function waitForOutput(server: ChildProcess, text: string): Promise<void> {
  const deadline = Date.now() + 60_000;
  while (Date.now() < deadline) {
    if (outputOf(server).includes(text)) return;
    if (server.exitCode !== null) {
      throw new Error(`server exited with code ${server.exitCode} before printing "${text}":\n${outputOf(server)}`);
    }
    await sleep(50);
  }
  throw new Error(`server did not print "${text}"`);
}

export async function waitForServers(
  serve: ChildProcess,
  connectServe: ChildProcess,
  httpPort: number,
): Promise<void> {
  await Promise.all([waitForOutput(serve, "Server started"), waitForPort(httpPort, connectServe)]);
}
