import { execFile } from "node:child_process";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { promisify } from "node:util";
import { fileURLToPath } from "node:url";
import { z } from "zod";

const executable = fileURLToPath(import.meta.resolve("opencode-ai/bin/opencode.exe"));
const id = z.string().regex(/^ses_[a-zA-Z0-9]+$/);
const part = z.looseObject({ type: z.string(), sessionID: id });
const session = z.looseObject({
  info: z.looseObject({ id, projectID: z.literal("global"), version: z.literal("1.19.6") }),
  messages: z.array(z.looseObject({
    info: z.looseObject({ id: z.string(), role: z.enum(["user", "assistant"]), sessionID: id }),
    parts: z.array(part),
  })).min(2),
}).refine(({ info, messages }) => messages.every(m =>
  m.info.sessionID === info.id && m.parts.every(p => p.sessionID === info.id)));
export type Session = z.infer<typeof session>;
type Tool = { name: "lookup" } | { name: "ship"; operationId: string };
const code = z.string().regex(/^PKG-[0-9]{6}$/);
const event = z.object({ type: z.string(), sessionID: id });

// Bind a trusted export to the replacement's empty workspace. Never import a user-supplied file.
export function relocate(raw: unknown, directory: string): Session {
  const saved = session.parse(raw);
  saved.info.directory = directory;
  saved.info.path = directory.replace(/^\//, "");
  for (const { info } of saved.messages) {
    if (info.role === "assistant") info.path = { cwd: directory, root: "/" };
  }
  return saved;
}

export async function runTurn(
  endpoint: string, signal: AbortSignal, prompt: string, tool?: Tool, previous?: Session,
) {
  const home = await mkdtemp(join(tmpdir(), "orders-"));
  const route = tool?.name === "ship" ? "ship/" + encodeURIComponent(tool.operationId) : "lookup";
  const config = {
    model: "gateway/chat", enabled_providers: ["gateway"],
    share: "disabled", autoupdate: false, snapshot: false,
    agent: { title: { disable: true }, summary: { disable: true } },
    provider: { gateway: {
      npm: "@ai-sdk/openai-compatible", name: "Gateway",
      options: { baseURL: endpoint + "/v1", apiKey: "unused" },
      models: { chat: { name: "chat", limit: { context: 16384, output: 2048 } } },
    } },
    permission: { "*": "deny", ...(tool && { ["orders_" + tool.name]: "allow" }) },
    mcp: tool ? { orders: { type: "remote", url: endpoint + "/" + route, oauth: false } } : {},
  };
  async function cli(...args: string[]) {
    signal.throwIfAborted();
    const result = promisify(execFile)(executable, ["--pure", ...args], {
      cwd: home, signal, timeout: 90_000, killSignal: "SIGKILL", encoding: "utf8",
      env: {
        HOME: home, PATH: "/usr/bin:/bin", OPENCODE_DISABLE_MODELS_FETCH: "1",
        OPENCODE_DISABLE_AUTOUPDATE: "1", OPENCODE_DISABLE_PROJECT_CONFIG: "1",
        OPENCODE_CONFIG_CONTENT: JSON.stringify(config),
      },
    });
    result.child.stdin?.end();
    const closed = new Promise<void>(resolve => result.child.once("close", () => resolve()));
    try {
      return (await result).stdout;
    } catch {
      signal.throwIfAborted();
      throw new Error(`OpenCode ${args[0]} failed. Check the CLI installation and gateway.`);
    } finally {
      await closed;
    }
  }

  try {
    if (previous) {
      await writeFile(join(home, "session.json"), JSON.stringify(relocate(previous, home)), { mode: 0o600 });
      await cli("import", "session.json");
    }
    const start = previous ? ["--session", previous.info.id] : ["--title", "Order A17"];
    const stream = await cli("run", "--format", "json", ...start, prompt);
    const events = stream.trim().split("\n").map(line => event.parse(JSON.parse(line)));
    const sessionId = id.parse(events[0]?.sessionID);
    if (events.some(e => e.type === "error" || e.sessionID !== sessionId) ||
        (previous && previous.info.id !== sessionId)) throw new Error("OpenCode did not finish this session");

    const saved = relocate(JSON.parse(await cli("export", sessionId)), "/workspace");
    if (saved.info.id !== sessionId) throw new Error("Unexpected export");
    if (previous && (saved.messages.length <= previous.messages.length ||
        previous.messages.some((message, i) => saved.messages[i]?.info.id !== message.info.id))) {
      throw new Error("Lost the imported conversation");
    }
    const last = saved.messages.at(-1)!;
    if (last.info.role !== "assistant" || last.info.finish !== "stop") throw new Error("Incomplete answer");
    const text = last.parts.filter(p => p.type === "text").map(p => z.string().parse(p.text)).join("");
    const [answer] = z.tuple([code]).parse(text.match(/\bPKG-[0-9]{6}\b/g));
    const tools = saved.messages.flatMap(message => message.parts.filter(part => part.type === "tool"));
    z.tuple([z.object({
      tool: z.literal("orders_lookup"),
      state: z.object({ status: z.literal("completed"), output: z.literal(answer) }),
    })]).parse(tools);
    return { saved, answer };
  } finally {
    await rm(home, { force: true, recursive: true });
  }
}
