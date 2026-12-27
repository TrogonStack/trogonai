import { execFile } from "node:child_process";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { promisify } from "node:util";
import { afterEach, describe, expect, it, vi } from "vitest";
import { brief, generate } from "../docs/samples/factory/agents.ts";

const signal = new AbortController().signal;

async function offlineProject() {
  return {
    ...await generate("build", {}, "offline", signal),
    ...await generate("spec", {}, "offline", signal),
  };
}

function answer(data: unknown) {
  return Response.json({ choices: [{ finish_reason: "stop", message: { content: JSON.stringify(data) } }] });
}

function gateway() {
  vi.stubEnv("PI_BASE_URL", "https://gateway.invalid/v1/");
  vi.stubEnv("PI_MODEL", "test-model");
  const request = vi.fn<typeof fetch>();
  vi.stubGlobal("fetch", request);
  return request;
}

afterEach(() => {
  vi.unstubAllGlobals();
  vi.unstubAllEnvs();
});

describe("software factory agents", () => {
  it("assembles an offline project whose tests catch a free-shipping boundary regression", async () => {
    const request = gateway();
    const files = await offlineProject();
    const review = await generate("review", files, "offline", signal);
    expect(JSON.parse(review["review.json"]!)).toMatchObject({ approved: true, findings: expect.any(Array) });
    expect(request).not.toHaveBeenCalled();
    const cwd = await mkdtemp(join(tmpdir(), "quote-"));
    try {
      for (const [name, source] of Object.entries(files)) await writeFile(join(cwd, name), source);
      const run = () => promisify(execFile)(process.execPath, ["--test", "quote.test.mjs"], { cwd });
      await run();
      const broken = files["quote.mjs"]!.replace(">= rates.freeFrom", "> rates.freeFrom");
      await writeFile(join(cwd, "quote.mjs"), broken);
      await expect(run()).rejects.toMatchObject({ code: 1 });
    } finally {
      await rm(cwd, { recursive: true, force: true });
    }
  });

  it("uses independent model decisions and sends only the canonical project for review", async () => {
    const request = gateway()
      .mockResolvedValueOnce(answer({ express: 1200, freeFrom: 5000, standard: 500 }))
      .mockResolvedValueOnce(answer({ cases: [
        { subtotal: 0, standard: 500, express: 1200 },
        { subtotal: 4999, standard: 500, express: 1200 },
        { subtotal: 5000, standard: 0, express: 1200 },
        { subtotal: 7342, standard: 0, express: 1200 },
      ] }))
      .mockResolvedValueOnce(answer({ approved: true, findings: ["Express stays at 1200 above 5000."] }));
    const build = await generate("build", {}, "model", signal);
    const spec = await generate("spec", {}, "model", signal);
    expect(spec["quote.test.mjs"]).toContain("7342");
    const files = { ...build, ...spec };
    const review = await generate("review", files, "model", signal);
    expect(review["review.json"]).toContain("Express stays at 1200");
    expect(request).toHaveBeenCalledTimes(3);
    for (const [index, [url, options]] of request.mock.calls.entries()) {
      expect(url).toBe("https://gateway.invalid/v1/chat/completions");
      expect(options?.redirect).toBe("error");
      expect(options?.headers).toEqual({ "Content-Type": "application/json" });
      const { messages, model } = JSON.parse(String(options?.body));
      expect(model).toBe("test-model");
      expect(messages[1].content).toContain(brief);
      expect(messages[1].content.includes(JSON.stringify(files))).toBe(index === 2);
    }
  });

  it("never accepts model code, incomplete output or an oversized body", async () => {
    gateway()
      .mockResolvedValueOnce(answer({ standard: 500, freeFrom: 5000, express: 1200, code: "process.exit()" }))
      .mockResolvedValueOnce(answer({ standard: "0; process.exit()", freeFrom: 5000, express: 1200 }))
      .mockResolvedValueOnce(Response.json({ choices: [{ finish_reason: "length", message: { content: "{}" } }] }))
      .mockResolvedValueOnce(new Response("x".repeat(65_537)));
    const build = () => generate("build", {}, "model", signal);
    await expect(build()).rejects.toThrow("Invalid build decision");
    await expect(build()).rejects.toThrow("Invalid build decision");
    await expect(build()).rejects.toThrow("complete JSON answer");
    await expect(build()).rejects.toThrow("too large");
  });

  it("requires distinct boundary cases and refuses a negative review", async () => {
    gateway()
      .mockResolvedValueOnce(answer({ cases: Array(4).fill({ subtotal: 0, standard: 500, express: 1200 }) }))
      .mockResolvedValueOnce(answer({ approved: false, findings: ["Check the threshold."] }));
    await expect(generate("spec", {}, "model", signal)).rejects.toThrow("boundary cases");
    await expect(generate("review", await offlineProject(), "model", signal)).rejects.toThrow("rejected");
  });

  it("rejects altered workspaces before a gateway sees them", async () => {
    const request = gateway();
    const files = await offlineProject();
    for (const name of ["quote.mjs", "quote.test.mjs"]) {
      const altered = { ...files, [name]: files[name] + "process.exit();\n" };
      await expect(generate("review", altered, "model", signal)).rejects.toThrow();
    }
    const wrong = files["quote.test.mjs"]!.replace('"standard":500', '"standard":0');
    await expect(generate("review", { ...files, "quote.test.mjs": wrong }, "model", signal))
      .rejects.toThrow("disagrees");
    expect(request).not.toHaveBeenCalled();
  });

  it("stops before requests with embedded credentials or cancelled roles", async () => {
    const request = gateway();
    await expect(generate("spec", {}, "model", AbortSignal.abort())).rejects.toMatchObject({ name: "AbortError" });
    const url = new URL("https://gateway.invalid/v1");
    url.username = "user";
    vi.stubEnv("PI_BASE_URL", url.href);
    await expect(generate("spec", {}, "model", signal)).rejects.toThrow("credential-free");
    expect(request).not.toHaveBeenCalled();
  });
});
