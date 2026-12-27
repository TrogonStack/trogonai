import { z } from "zod";

export const brief = "Quote shipping in integer cents for subtotals from 0 to 100000. " +
  "Standard costs 500 below 5000 and is free at or above 5000. Express always costs 1200.";

const cents = z.int().min(0).max(100_000);
const rates = z.strictObject({ standard: cents, freeFrom: cents, express: cents });
const example = z.strictObject({ subtotal: cents, standard: cents, express: cents });
const suite = z.strictObject({ cases: z.array(example).min(4).max(8) });
const review = z.strictObject({
  approved: z.boolean(),
  findings: z.array(z.string().trim().min(1).max(300)).min(1).max(5),
});
const offline = {
  build: { standard: 500, freeFrom: 5000, express: 1200 },
  spec: { cases: [
    { subtotal: 0, standard: 500, express: 1200 },
    { subtotal: 4999, standard: 500, express: 1200 },
    { subtotal: 5000, standard: 0, express: 1200 },
    { subtotal: 5001, standard: 0, express: 1200 },
  ] },
  review: { approved: true, findings: [
    "Standard shipping drops from 500 to 0 at 5000 cents.",
    "The tests cover both sides of the threshold and charge 1200 for express in every case.",
  ] },
};

// Only validated numbers become source literals. No model-supplied code runs.
function build(table: z.infer<typeof rates>) {
  return `const rates = ${JSON.stringify(table)};

export function quote(subtotal, service) {
  if (service === "express") return rates.express;
  if (service === "standard") return subtotal >= rates.freeFrom ? 0 : rates.standard;
  throw new Error("Unknown shipping service");
}
`;
}

function spec({ cases }: z.infer<typeof suite>) {
  const inputs = new Set(cases.map(c => c.subtotal));
  if (inputs.size !== cases.length || ![0, 4999, 5000].every(n => inputs.has(n)) ||
      !cases.some(c => c.subtotal > 5000)) throw new Error("Missing or duplicate boundary cases");
  return `const cases = ${JSON.stringify(cases)};
import assert from "node:assert/strict";
import { test } from "node:test";
import { quote } from "./quote.mjs";

for (const { subtotal, standard, express } of cases) {
  test("Shipping on " + subtotal + " cents", () => {
    assert.equal(quote(subtotal, "standard"), standard);
    assert.equal(quote(subtotal, "express"), express);
  });
}
`;
}

const source = z.string().max(4096);
const project = z.strictObject({ "quote.mjs": source, "quote.test.mjs": source });

// Validate the complete submitted files before sharing anything with the reviewer.
function check(files: Record<string, string>) {
  const verified = project.parse(files);
  const { "quote.mjs": module, "quote.test.mjs": tests } = verified;
  const literal = /^const cases = (\[.*\]);\n/.exec(tests)?.[1];
  if (!literal || module !== build(offline.build)) throw new Error("Unexpected pricing module or test format");
  const plan = suite.parse({ cases: JSON.parse(literal) });
  if (tests !== spec(plan) || plan.cases.some(c =>
    c.standard !== (c.subtotal < 5000 ? 500 : 0) || c.express !== 1200
  )) throw new Error("Test suite disagrees with the brief");
  return verified;
}

const gateway = z.object({
  PI_BASE_URL: z.url({ protocol: /^https$/ }).refine(value => {
    const url = new URL(value);
    return !url.username && !url.password && !url.search && !url.hash;
  }),
  PI_MODEL: z.string().trim().min(1).max(256),
});
const completion = z.object({
  choices: z.tuple([z.object({
    finish_reason: z.literal("stop"),
    message: z.object({ content: z.string().min(1).max(4096) }),
  })]),
});

export function modelSettings() {
  const settings = gateway.safeParse(process.env);
  if (!settings.success) throw new Error("Set PI_BASE_URL to a credential-free HTTPS API base and PI_MODEL to a model ID");
  return settings.data;
}

async function ask(instruction: string, schema: z.ZodType, signal: AbortSignal): Promise<unknown> {
  const { PI_BASE_URL, PI_MODEL } = modelSettings();
  const response = await fetch(PI_BASE_URL.replace(/\/$/, "") + "/chat/completions", {
    method: "POST", redirect: "error", signal: AbortSignal.any([signal, AbortSignal.timeout(60_000)]),
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      model: PI_MODEL, temperature: 0, max_tokens: 2048, response_format: { type: "json_object" },
      messages: [
        { role: "system", content: "Return only JSON matching " + JSON.stringify(z.toJSONSchema(schema)) },
        { role: "user", content: brief + "\n" + instruction },
      ],
    }),
  });
  if (!response.ok || !response.body) {
    await response.body?.cancel();
    throw new Error(`Gateway request failed (HTTP ${response.status})`);
  }
  const chunks: Uint8Array[] = [];
  let bytes = 0;
  for await (const chunk of response.body) {
    bytes += chunk.length;
    if (bytes > 64 * 1024) throw new Error("Gateway response too large");
    chunks.push(chunk);
  }
  try {
    const { choices } = completion.parse(JSON.parse(Buffer.concat(chunks).toString("utf8")));
    return JSON.parse(choices[0].message.content);
  } catch {
    throw new Error("Expected one complete JSON answer");
  }
}

export async function generate(
  task: "build" | "spec" | "review", files: Record<string, string>, mode: "offline" | "model", signal: AbortSignal,
): Promise<Record<string, string>> {
  signal.throwIfAborted();
  async function decide<S extends z.ZodType>(schema: S, instruction: string) {
    const input = mode === "model" ? await ask(instruction, schema, signal) : offline[task];
    const decision = schema.safeParse(input);
    if (!decision.success) throw new Error(`Invalid ${task} decision`);
    return decision.data;
  }
  if (task === "build") {
    const table = await decide(rates, "Build a price table. freeFrom is the inclusive standard shipping waiver threshold.");
    return { "quote.mjs": build(table) };
  }
  if (task === "spec") {
    const plan = await decide(suite, "Design distinct shipping test cases with expected fees for both services. " +
      "Include subtotals 0, 4999, 5000 and at least one above 5000.");
    return { "quote.test.mjs": spec(plan) };
  }
  const verified = check(files);
  const report = await decide(review, "Review the module and tests against the brief. " +
    "Explain the shipping boundary and express behavior in your findings. Approve only if both are correct.\n" +
    JSON.stringify(verified));
  if (!report.approved) throw new Error("Reviewer rejected the project");
  return { "review.json": JSON.stringify(report) + "\n" };
}
