import { closeSync, fstatSync, openSync, readFileSync, writeFileSync } from "node:fs";
import type { Client } from "@durable-nats/sdk";
import { z } from "zod";
import { page } from "./inspect-actor.ts";

const maxBytes = 8 * 1024 * 1024;
const maxEntries = 500;
const message = z.object({ role: z.string(), content: z.string() });
const chatMessage = message.extend({
  tool_calls: z.array(z.object({ function: z.object({ name: z.string() }) })).optional(),
}).transform(({ role, content, tool_calls }) => ({
  role, content: content || tool_calls?.map(call => call.function.name).join(", ") || "",
}));
const conversation = z.union([
  z.object({ history: z.array(z.string()), pending: z.string().optional() }).transform(state => [
    ...state.history.map(content => ({ role: "message", content })),
    ...(state.pending ? [{ role: "pending", content: state.pending }] : []),
  ]),
  z.object({ messages: z.array(chatMessage) }).transform(state => state.messages),
]);
const snapshot = page.extend({
  at: z.iso.datetime(),
  event: z.string(),
  entries: page.shape.entries.max(maxEntries),
  messages: z.array(message).optional(),
});
export type Snapshot = z.infer<typeof snapshot>;

export async function observeActor(
  client: Client, name: string, key: string, event: string, transcript: boolean,
): Promise<Snapshot> {
  const actor = client.actor(name, key);
  const entries: Snapshot["entries"] = [];
  let nextSequence: number | undefined;
  do {
    const result = await actor.inspect({ afterSequence: nextSequence ?? 0, limit: 100 });
    entries.push(...result.entries);
    nextSequence = result.nextSequence;
  } while (nextSequence !== undefined && entries.length < maxEntries);

  // Inspection and the committed view are two independent reads.
  const messages = transcript ? await client.object({
    name, initialState: {}, handlers: {},
    views: { transcript: ctx => conversation.safeParse(ctx.state).data },
  }, key).view("transcript") : undefined;
  return snapshot.parse({ name, key, entries, nextSequence, at: new Date().toISOString(), event, messages });
}

// The supervisor owns one new private file for the lifetime of the demo.
let recording: { path: string; fd: number } | undefined;
export async function recordActor(client: Client, name: string, key: string, event = "Snapshot") {
  const path = process.env.DURABLE_NATS_TIMELINE;
  if (!path) return;
  if (!recording) {
    const fd = openSync(path, "wx", 0o600);
    recording = { path, fd };
    process.once("exit", () => closeSync(fd));
  }
  if (recording.path !== path) throw new Error("Cannot change timeline file during a demo");
  const frame = await observeActor(client, name, key, event, true);
  const line = JSON.stringify(frame) + "\n";
  if (fstatSync(recording.fd).size + Buffer.byteLength(line) > maxBytes) {
    throw new Error("Timeline exceeds 8 MiB");
  }
  writeFileSync(recording.fd, line);
}

export function readTimeline(path: string): Snapshot[] {
  const fd = openSync(path, "r");
  try {
    const stat = fstatSync(fd);
    if (!stat.isFile() || stat.size > maxBytes) throw new Error("Expected a timeline file up to 8 MiB");
    const lines = readFileSync(fd, "utf8").trimEnd().split("\n");
    return lines.map((line, index) => {
      try {
        return snapshot.parse(JSON.parse(line));
      } catch {
        throw new Error(`Invalid timeline snapshot on line ${index + 1}`);
      }
    });
  } finally {
    closeSync(fd);
  }
}
