import { on } from "node:events";
import { emitKeypressEvents, type Key } from "node:readline";
import { isDeepStrictEqual, stripVTControlCharacters } from "node:util";
import { z } from "zod";
import { observeActor, readTimeline, type Snapshot } from "./actor-timeline.ts";

const clean = (text: string) => stripVTControlCharacters(text).replace(/[\p{Cc}\p{Bidi_Control}\p{Zl}\p{Zp}]/gu, " ");
const clamp = (n: number, last: number) => Math.max(0, Math.min(n, last));
const accent = (text: string) => process.env.NO_COLOR === undefined ? `\x1b[1;36m${text}\x1b[0m` : text;

function details(frame: Snapshot, index: number) {
  const item = frame.entries[index];
  const lines: string[] = [];
  if (item) {
    lines.push(
      `Call ${index + 1}/${frame.entries.length}   ${item.method} · ${item.invocationId}   [${item.status}]`,
      `Attempt ${item.attempt}/${item.maxAttempts}   Checkpoint ${item.checkpointIndex}   Expired leases ${item.leaseExpirations}`,
      `Pending instructions ${item.pendingInstructions}`,
    );
    if (item.waitId) lines.push(`Waiting for decision or signal · ${item.waitId}`);
    if (item.child) {
      const { name, key, invocationId } = item.child;
      lines.push(`Waiting for child · ${name}/${key}/${invocationId}`);
    }
  } else lines.push("No retained calls");
  if (frame.nextSequence !== undefined) lines.push(`More calls after sequence ${frame.nextSequence}`);
  lines.push("", "COMMITTED CONVERSATION");
  if (!frame.messages) lines.push("Transcript disabled or unavailable");
  else if (!frame.messages.length) lines.push("No committed messages");
  else for (const { role, content } of frame.messages) lines.push(`${role}  ${content}`);
  return lines.map(clean);
}

export class Timeline {
  private frames: Snapshot[];
  private position = 0;
  private call = 0;
  private scroll = 0;

  constructor(frames: Snapshot[]) {
    if (!frames.length) throw new Error("No snapshots");
    this.frames = frames;
    this.focus();
  }

  private focus() {
    const frame = this.frames[this.position]!;
    const prior = this.frames.slice(0, this.position).reverse().find(f => f.name === frame.name && f.key === frame.key);
    const changed = prior ? frame.entries.findIndex((item, i) => !isDeepStrictEqual(item, prior.entries[i])) : -1;
    const active = frame.entries.findIndex(item => item.status === "running" || item.status === "suspended");
    this.call = changed >= 0 ? changed : active >= 0 ? active : Math.max(0, frame.entries.length - 1);
  }

  append(frame: Snapshot) {
    this.frames.push(frame);
    if (this.frames.length > 100) this.frames.shift();
    this.move("end");
  }

  move(key: string) {
    const last = this.frames.length - 1;
    if (key === "j" || key === "k") {
      this.scroll = Math.max(0, this.scroll + (key === "j" ? 1 : -1));
      return;
    }
    this.scroll = 0;
    if (key === "left" || key === "right") this.position = clamp(this.position + (key === "left" ? -1 : 1), last);
    if (key === "home") this.position = 0;
    if (key === "end") this.position = last;
    if (["left", "right", "home", "end"].includes(key)) this.focus();
    if (key === "up") this.call--;
    if (key === "down") this.call++;
    this.call = clamp(this.call, this.frames[this.position]!.entries.length - 1);
  }

  screen(columns: number, rows: number, live: boolean) {
    const frame = this.frames[this.position]!;
    const width = Math.max(20, Math.min(columns - 3, 200));
    const visible = Math.max(1, rows - 7);
    const wrap = new RegExp(`.{1,${width}}`, "gu");
    const body = details(frame, this.call).flatMap(line => line.match(wrap) ?? [""]);
    this.scroll = clamp(this.scroll, body.length - visible);
    const crop = (line: string) => Array.from(clean(line)).slice(0, width).join("");
    const title = `${live ? "LIVE" : "REPLAY"}   ${this.position + 1}/${this.frames.length}   ${frame.name}/${frame.key}   ${frame.at}`;
    const help = "← → time   ↑ ↓ call   j/k scroll   " + (live ? "r refresh   " : "") + "q quit";
    return [
      accent(crop(title)), crop(frame.event), "─".repeat(width),
      ...body.slice(this.scroll, this.scroll + visible),
      "─".repeat(width), accent(crop(help)),
    ].map(line => " " + line).join("\n");
  }
}

async function browse(frames: Snapshot[], refresh?: () => Promise<Snapshot>) {
  const { stdin, stdout } = process;
  if (!stdin.isTTY || !stdout.isTTY) {
    for (const frame of frames) stdout.write(JSON.stringify(frame) + "\n");
    return;
  }
  const timeline = new Timeline(frames);
  const draw = () => stdout.write("\x1b[H\x1b[2J" + timeline.screen(stdout.columns, stdout.rows, !!refresh));
  emitKeypressEvents(stdin);
  stdin.setRawMode(true);
  stdout.on("resize", draw);
  stdout.write("\x1b[?1049h\x1b[?25l");
  try {
    draw();
    for await (const [, key] of on(stdin, "keypress") as AsyncIterable<[string, Key]>) {
      if (key.name === "q" || (key.ctrl && key.name === "c")) return;
      if (key.name === "r" && refresh) timeline.append(await refresh());
      else if (key.name) timeline.move(key.name);
      draw();
    }
  } finally {
    stdout.off("resize", draw);
    stdin.setRawMode(false);
    stdin.pause();
    stdout.write("\x1b[?25h\x1b[?1049l");
  }
}

if (import.meta.main) {
  const id = z.string().min(1);
  const options = z.union([
    z.tuple([z.literal("replay"), id]),
    z.tuple([z.literal("live"), id, id, id]).rest(z.literal("--transcript")),
  ]).parse(process.argv.slice(2));
  if (options[0] === "replay") {
    await browse(readTimeline(options[1]));
  } else {
    const [, group, name, key, transcript] = options;
    const { Client } = await import("@durable-nats/sdk");
    const client = await Client.connect({
      group,
      natsUrl: process.env.DURABLE_NATS_URL ?? "nats://127.0.0.1:4222",
      httpUrl: process.env.DURABLE_NATS_HTTP_URL ?? "http://127.0.0.1:8080",
    });
    try {
      const refresh = () => observeActor(client, name, key, "Queue and committed view sampled separately", !!transcript);
      await browse([await refresh()], refresh);
    } finally {
      await client.close();
    }
  }
}
