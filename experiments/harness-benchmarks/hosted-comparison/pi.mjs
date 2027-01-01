// The caller chooses an installed Pi version. Never load a profile or a user tool.
import { readFile } from "node:fs/promises";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

const root = process.argv[2];
const directory = (name) => join(root, "node_modules", "@earendil-works", name);
const load = (name, entry) => import(pathToFileURL(join(directory(name), "dist", entry)));
const { Agent } = await load("pi-agent-core", "index.js");
const { streamSimple } = await load("pi-ai", "api/openai-completions.js");
const versions = await Promise.all(["pi-agent-core", "pi-ai"].map(async (name) =>
  JSON.parse(await readFile(join(directory(name), "package.json"), "utf8")).version
));
let input = "";
for await (const part of process.stdin) input += part;
const { baseUrl, modelId, instructions, history, prompt, cancel, live } = JSON.parse(input);
if (new URL(baseUrl).hostname !== "127.0.0.1") throw new Error("Expected loopback");
const report = (event) => process.stdout.write(JSON.stringify(event) + "\n");
const model = {
  api: "openai-completions", provider: "localproxy", baseUrl, id: modelId, name: modelId,
  input: ["text"], reasoning: false, contextWindow: 128000, maxTokens: 128,
  cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
  compat: { supportsStore: false, supportsDeveloperRole: false, supportsUsageInStreaming: true,
    ...(live ? { maxTokensField: "max_tokens" } : {}) },
};
const messages = history.map(({role, text}) => ({
  role, content: live && role === "user" ? text : [{ type: "text", text }], timestamp: 1,
  ...(role === "assistant" ? {
    api: model.api, provider: model.provider, model: model.id, stopReason: "stop",
    usage: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, totalTokens: 0, cost: {...model.cost, total: 0} },
  } : {}),
}));
const agent = new Agent({
  initialState: { systemPrompt: instructions, model, messages, tools: [], thinkingLevel: "off" },
  streamFn: (route, context, options) => streamSimple(route, context, {...options, maxTokens: 128, maxRetries: 0}),
  getApiKey: () => "loopback-test",
});
agent.subscribe(event => {
  if (event.type === "message_update" && event.assistantMessageEvent.type === "text_delta") {
    report({text: event.assistantMessageEvent.delta});
    if (cancel) agent.abort();
  }
});
report({versions});
await agent.prompt(live ? { role: "user", content: prompt, timestamp: 1 } : prompt);
report({stop: agent.state.messages.at(-1)?.stopReason});
