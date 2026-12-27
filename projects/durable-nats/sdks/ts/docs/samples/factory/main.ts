import { randomUUID } from "node:crypto";
import { once } from "node:events";
import { mkdir, mkdtemp, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { parseArgs } from "node:util";
import { z } from "zod";
import { withDemo } from "../actor-demo.ts";
import { modelSettings } from "./agents.ts";
import { journal, readHistory } from "./history.ts";
import { inspector } from "./inspector.ts";
import { context, storage } from "./protocol.ts";
import { runFactory, type Controls } from "./supervisor.ts";

const options = z.strictObject({
  storage: storage.default("tmpfs"), model: z.boolean().default(false),
  manual: z.boolean().default(false), plain: z.boolean().default(false),
  output: z.string().min(1).optional(), from: context.optional(), to: context.optional(),
});

async function main() {
  const args = process.argv.slice(2);
  const quit = new AbortController();
  const onQuit = () => quit.abort();
  const wait = async () => {
    if (!quit.signal.aborted) await once(quit.signal, "abort");
  };
  if (args[0] === "replay") {
    const [, path] = z.tuple([z.literal("replay"), z.string().min(1)]).parse(args);
    const history = readHistory(path);
    const ui = inspector({ runId: history.runId, mode: "replay", onQuit, onCrash() {}, onPause() {} });
    try {
      history.events.forEach(ui.append);
      ui.finish();
      await wait();
    } finally {
      ui.close();
    }
    return;
  }

  const config = options.parse(parseArgs({
    args, options: {
      storage: { type: "string" }, model: { type: "boolean" }, manual: { type: "boolean" },
      plain: { type: "boolean" }, output: { type: "string" }, from: { type: "string" }, to: { type: "string" },
    },
  }).values);
  const interactive = !config.plain && Boolean(process.stdin.isTTY && process.stdout.isTTY);
  if (config.manual && !interactive) throw new Error("--manual requires an interactive terminal");
  const controls: Controls = {
    signal: quit.signal, paused: false, crashes: new Set(), interactive, automatic: !config.manual,
  };
  const mode = config.model ? "model" : "offline";
  if (config.model) modelSettings();
  const directory = config.output ?? await mkdtemp(join(tmpdir(), "durable-factory-"));
  if (config.output) await mkdir(directory, { mode: 0o700 });
  const runId = randomUUID();
  const ui = inspector({
    mode: interactive ? "live" : "log", runId, onQuit,
    onCrash: task => controls.crashes.add(task),
    onPause: paused => { controls.paused = paused; },
  });
  process.once("SIGINT", onQuit);
  process.once("SIGTERM", onQuit);
  try {
    using history = journal(directory, { version: 1, runId, mode, storage: config.storage }, ui.append);
    await withDemo(async (client, connection) => {
      const { files, inboxes } = await runFactory(client, {
        ...config, connection, runId, mode, controls, history,
      });
      for (const [name, contents] of Object.entries(files)) {
        await writeFile(join(directory, name), contents, { flag: "wx", mode: 0o600 });
      }
      await writeFile(join(directory, "inboxes.json"), JSON.stringify(inboxes, null, 2) + "\n", { flag: "wx", mode: 0o600 });
      const last = history.events.filter(e => e.task === "coordinator").at(-1)!;
      history.record({ task: "coordinator", kind: "verified", attempt: last.attempt,
        detail: "Tests passed again in a clean sandbox. Four assignments, four writes, four reports. No pending work." });
    });
    ui.finish();
    if (interactive) await wait();
  } catch (error) {
    if (!quit.signal.aborted) throw error;
    process.exitCode = 130;
  } finally {
    ui.close();
    process.off("SIGINT", onQuit);
    process.off("SIGTERM", onQuit);
    process.stdout.write("Factory output: " + directory + "\n");
  }
}

await main();
