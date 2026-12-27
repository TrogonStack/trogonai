import { execFile } from "node:child_process";
import { randomUUID } from "node:crypto";
import { promisify } from "node:util";
import { describe, expect, it } from "vitest";
import {
  cleanupBox, cleanupVolume, hostId, type Placement, startBox,
} from "../docs/samples/factory/sandbox.ts";

function placement(storage: Placement["storage"]): Placement {
  return { storage, name: "factory-" + randomUUID(), volume: "factory-" + randomUUID() };
}

it("rejects malformed resource names and context flags before calling Docker", async () => {
  const p = placement("volume");
  await expect(cleanupBox({ ...p, name: "unrelated" })).rejects.toThrow();
  await expect(cleanupVolume({ ...p, volume: p.volume + ",dst=/tmp" })).rejects.toThrow();
  await expect(hostId("--host")).rejects.toThrow();
});

describe.skipIf(process.env["DURABLE_NATS_E2E"] !== "1")("factory sandboxes", () => {
  it.each(["volume", "tmpfs"] as const)("replaces a killed %s worker and tests its files", async storage => {
    const first = placement(storage);
    const project = {
      "quote.mjs": "export const price = 25;",
      "quote.test.mjs": [
        'import test from "node:test";',
        'import assert from "node:assert/strict";',
        'import { price } from "./quote.mjs";',
        'test("price", () => assert.equal(price, 25));',
      ].join("\n"),
    };
    try {
      await using box = await startBox(first);
      await expect(box.write({ "../quote.mjs": "" })).rejects.toThrow();
      await expect(box.write({ "quote.mjs": "x".repeat(16_385) })).rejects.toThrow();
      expect(await box.read()).toEqual({});
      await box.write(project);
      await cleanupBox({ ...first, volume: "factory-" + randomUUID() });
      expect(await box.read()).toEqual(project);
      await cleanupBox(first);
      await expect(box.read()).rejects.toThrow();
      await using replacement = await startBox(first);
      await box.kill(); // The stale handle must not remove a replacement with the same name.
      expect(await replacement.read()).toEqual(storage === "volume" ? project : {});
      if (storage === "tmpfs") await replacement.write(project);
      const report = await replacement.runTests();
      expect(report).toBe("ok 1 - price\n# tests 1\n# pass 1\n# fail 0");
      await replacement.write({ "quote.mjs": "export const price = 26;" });
      await expect(replacement.runTests()).rejects.toThrow();
    } finally {
      await cleanupVolume(first);
      await cleanupVolume(first);
    }
  });

  it("refuses to mount or delete a volume it did not label", async () => {
    const p = placement("volume");
    const exec = promisify(execFile);
    await exec("docker", ["volume", "create", p.volume]);
    try {
      await expect(startBox(p)).rejects.toThrow("Refusing a volume");
      await cleanupVolume(p);
      const info = await exec("docker", ["volume", "inspect", "--format", "{{.Name}}", p.volume]);
      expect(info.stdout.trim()).toBe(p.volume);
    } finally {
      await exec("docker", ["volume", "rm", p.volume]);
    }
  });
});
