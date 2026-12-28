import { closeSync, fstatSync, openSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { z } from "zod";
import { event, mode, storage, type FactoryEvent, type Notice } from "./protocol.ts";

const header = z.strictObject({ version: z.literal(1), runId: z.uuid(), mode, storage });
const limit = 1024;

export function journal(directory: string, metadata: z.infer<typeof header>, show: (event: FactoryEvent) => void) {
  const events: FactoryEvent[] = [];
  const file = openSync(join(directory, "history.jsonl"), "wx", 0o600);
  try {
    writeFileSync(file, JSON.stringify(header.parse(metadata)) + "\n");
  } catch (error) {
    closeSync(file);
    throw error;
  }
  return {
    events,
    record(notice: Notice) {
      if (events.length >= limit) throw new Error("Factory history limit reached");
      const next = event.parse({ ...notice, seq: events.length + 1, at: Date.now() });
      writeFileSync(file, JSON.stringify(next) + "\n");
      events.push(next);
      show(next);
    },
    [Symbol.dispose]() { closeSync(file); },
  };
}

export function readHistory(path: string) {
  const file = openSync(path, "r");
  try {
    const stat = fstatSync(file);
    if (!stat.isFile() || stat.size > 4 * 1024 * 1024) throw new Error("Expected a factory history up to 4 MiB");
    const [first, ...lines] = readFileSync(file, "utf8").trimEnd().split("\n");
    if (!first || lines.length > limit) throw new Error("Invalid factory history length");
    const metadata = header.parse(JSON.parse(first));
    const events = lines.map((line, index) => {
      const item = event.parse(JSON.parse(line));
      if (item.seq !== index + 1) throw new Error("Missing or reordered event at line " + (index + 2));
      return item;
    });
    return { ...metadata, events };
  } finally {
    closeSync(file);
  }
}
