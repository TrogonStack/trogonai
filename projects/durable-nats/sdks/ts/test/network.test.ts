import { describe, it, expect } from "vitest";
import { publishSubject, workerSubject, newCorrId } from "../src/network.js";
import { readFileSync } from "node:fs";

describe("publishSubject", () => {
  it("matches the shared full-origin route vectors", () => {
    const cases = JSON.parse(readFileSync(new URL("../../../conformance/routing_subjects.json", import.meta.url), "utf8")) as Array<{
      name: string; text: string; repeat: number; suffix: string; requestSubject: string; workerSubject: string;
    }>;
    for (const entry of cases) {
      expect(publishSubject(entry.text.repeat(entry.repeat) + entry.suffix), entry.name)
        .toBe(entry.requestSubject);
      expect(workerSubject(entry.text.repeat(entry.repeat) + entry.suffix), entry.name)
        .toBe(entry.workerSubject);
    }
  });
  it("encodes 'default' origin to base64url-nopad", () => {
    // "default" in base64url-nopad = ZGVmYXVsdA
    const subject = publishSubject("default");
    expect(subject).toBe("workflow.requests.ZGVmYXVsdA");
  });

  it("uses base64url encoding (no +, /, or = chars)", () => {
    const subjects = [
      publishSubject("my-service"),
      publishSubject("group/workers"),
      publishSubject("test origin with spaces"),
    ];
    for (const s of subjects) {
      const encoded = s.replace("workflow.requests.", "");
      expect(encoded).not.toMatch(/[+/=]/);
    }
  });

  it("always starts with 'workflow.requests.'", () => {
    expect(publishSubject("foo")).toMatch(/^workflow\.requests\./);
    expect(publishSubject("")).toMatch(/^workflow\.requests\./);
  });

  it("different origins produce different subjects", () => {
    expect(publishSubject("a")).not.toBe(publishSubject("b"));
    expect(publishSubject("group-1")).not.toBe(publishSubject("group-2"));
  });
});

describe("newCorrId", () => {
  it("returns a 32-character hex string", () => {
    const id = newCorrId();
    expect(id).toMatch(/^[0-9a-f]{32}$/);
  });

  it("generates unique IDs", () => {
    const ids = new Set(Array.from({ length: 100 }, () => newCorrId()));
    expect(ids.size).toBe(100);
  });
});
