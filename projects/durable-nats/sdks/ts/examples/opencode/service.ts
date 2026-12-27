import { randomInt, randomUUID } from "node:crypto";
import { once } from "node:events";
import { createServer, type IncomingMessage, type ServerResponse } from "node:http";
import { Readable } from "node:stream";
import { pipeline } from "node:stream/promises";
import { z } from "zod";

const order = z.strictObject({ orderId: z.literal("A17") });
const call = z.object({ name: z.enum(["lookup", "ship"]), arguments: order });
const rpc = z.object({
  jsonrpc: z.literal("2.0"), id: z.union([z.string(), z.number()]).optional(),
  method: z.string(), params: z.unknown().optional(),
});
const chat = z.object({
  messages: z.array(z.looseObject({ role: z.enum(["system", "user", "assistant", "tool"]) })),
  tools: z.array(z.object({
    type: z.literal("function"), function: z.looseObject({ name: z.enum(["orders_lookup", "orders_ship"]) }),
  })).optional(),
});
export type Chat = z.infer<typeof chat>;
export type Complete = (input: Chat, signal: AbortSignal) => Promise<Response>;

export function gateway(): Complete {
  const { PI_BASE_URL, PI_MODEL } = z.object({
    PI_BASE_URL: z.url({ protocol: /^https$/ }).refine(value => {
      const url = new URL(value);
      return !url.username && !url.password && !url.search && !url.hash;
    }),
    PI_MODEL: z.string().min(1),
  }).parse(process.env);
  return (input, signal) => fetch(PI_BASE_URL.replace(/\/$/, "") + "/chat/completions", {
    method: "POST", signal, redirect: "error", headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ ...input, model: PI_MODEL, stream: true, temperature: 0, max_tokens: 2048 }),
  });
}

// The supervisor hosts the synthetic order service and counts requests outside every worker.
export async function serve(complete: Complete) {
  const root = "/" + randomUUID();
  const tracking = `PKG-${randomInt(100000, 1000000)}`;
  const counts = { model: 0, lookup: 0, ship: 0 };
  const ledger = new Map<string, string>();
  let commit!: () => void;
  const committed = new Promise<void>(resolve => { commit = resolve; });
  const server = createServer((request, response) => {
    handle(request, response).catch(() => {
      if (!response.headersSent) response.writeHead(400);
      response.end();
    });
  });

  async function handle(request: IncomingMessage, response: ServerResponse) {
    if (!request.url?.startsWith(root + "/") || request.method !== "POST") {
      response.writeHead(405).end();
      return;
    }
    let raw = "";
    request.setEncoding("utf8");
    for await (const chunk of request) {
      raw += chunk;
      if (raw.length > 256 * 1024) throw new Error("Request too large");
    }
    const body: unknown = JSON.parse(raw);
    const route = request.url.slice(root.length + 1);
    if (route === "v1/chat/completions") {
      const input = chat.parse(body);
      // Exclude OpenCode's host-specific system context from the remote request.
      input.messages = [
        { role: "system", content: "You handle synthetic orders. Follow the user's instructions exactly." },
        ...input.messages.filter(message => message.role !== "system"),
      ];
      const stop = new AbortController();
      response.once("close", () => stop.abort());
      if (++counts.model > 4) throw new Error("Unexpected extra model request");
      const stream = await complete(input, AbortSignal.any([stop.signal, AbortSignal.timeout(60_000)]));
      if (!stream.ok || !stream.body) throw new Error("Gateway failed");
      response.writeHead(200, { "Content-Type": "text/event-stream" });
      await pipeline(Readable.fromWeb(stream.body), response);
      return;
    }

    // This stateless MCP endpoint advertises just the operation allowed for this turn.
    const [action, encoded] = z.union([
      z.tuple([z.literal("lookup")]), z.tuple([z.literal("ship"), z.string().min(1)]),
    ]).parse(route.split("/"));
    const { id, method, params } = rpc.parse(body);
    const reply = (result: unknown) => {
      response.writeHead(200, { "Content-Type": "application/json" });
      response.end(JSON.stringify({ jsonrpc: "2.0", id, result }));
    };
    if (id === undefined) {
      response.writeHead(202).end();
      return;
    }
    if (method === "initialize") {
      const { protocolVersion } = z.object({ protocolVersion: z.string() }).parse(params);
      return reply({ protocolVersion, capabilities: { tools: {} }, serverInfo: { name: "orders", version: "1" } });
    }
    if (method === "tools/list") {
      const description = action === "lookup" ? "Get the tracking code for A17" : "Issue a shipping label for A17";
      return reply({ tools: [{ name: action, description, inputSchema: z.toJSONSchema(order, { target: "draft-7" }) }] });
    }
    if (method !== "tools/call" || call.parse(params).name !== action) throw new Error("Unknown operation");
    counts[action]++;
    if (action === "lookup") return reply({ content: [{ type: "text", text: tracking }] });

    // Hold the reply after the effect commits. Cancellation cannot undo it.
    const operationId = decodeURIComponent(encoded);
    if (!ledger.has(operationId)) ledger.set(operationId, `LABEL-${randomInt(100000, 1000000)}`);
    commit();
  }

  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const { port } = z.object({ port: z.number() }).parse(server.address());
  return {
    endpoint: `http://127.0.0.1:${port}${root}`, tracking, counts, committed,
    receipt: (id: string) => ledger.get(id),
    async close() {
      const closed = once(server, "close");
      server.close();
      server.closeAllConnections();
      await closed;
    },
  };
}
