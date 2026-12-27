import { describe, expect, it } from "vitest";
import { loadJournal } from "../src/coroutine.js";
import { JournalLoadError, defaultCodec, type DurablePromise } from "../src/index.js";
import { SpyNetwork, createPromise } from "./helpers/replayHarness.js";

function child(id: string): DurablePromise {
  return { id, state: "pending", param: {}, value: {}, tags: {}, timeoutAt: 1_000, createdAt: 1 };
}

describe("journal pages", () => {
  it("reads consecutive pages across detached children and stops at the first missing position", async () => {
    const network = new SpyNetwork();
    const reads: unknown[] = [];
    network.intercept(({ head, data, kind }) => {
      reads.push(data);
      const { id } = data as { id: string };
      if (id === "root.0" || id === "root.3") {
        const next = id === "root.0" ? "root.1" : "root.4";
        return { head: { ...head, status: 200 }, data: { promise: child(id), journalTail: [child(next)] }, kind };
      }
      if (id === "root.d2") return { head: { ...head, status: 200 }, data: { promise: child(id) }, kind };
      return undefined;
    });
    const cache = new Map<string, DurablePromise>();
    const journal = await loadJournal("root", network, cache);
    expect([...journal.ids]).toEqual(["root.0", "root.1", "root.d2", "root.3", "root.4"]);
    expect([...cache.keys()]).toEqual([...journal.ids]);
    expect(reads).toEqual([
      { id: "root.0", journalLimit: 32 },
      { id: "root.2", journalLimit: 32 },
      { id: "root.d2", journalLimit: 32 },
      { id: "root.3", journalLimit: 32 },
      { id: "root.5", journalLimit: 32 },
      { id: "root.d5", journalLimit: 32 },
    ]);
  });

  it.each([
    { preloaded: 0, next: 32 },
    { preloaded: 1, next: 33 },
  ])("reads past a full page without journalComplete (preloaded: $preloaded)", async ({ preloaded, next }) => {
    const network = new SpyNetwork();
    const reads: unknown[] = [];
    const ids = Array.from({ length: 35 }, (_, i) => `root.${i}`);
    const cache = new Map<string, DurablePromise>();
    if (preloaded) cache.set("root.0", child("root.0"));
    network.intercept(({ head, data, kind }) => {
      reads.push(data);
      const { id } = data as { id: string };
      if (id === ids[preloaded]) {
        const journalTail = ids.slice(preloaded + 1, next).map(child);
        return { head: { ...head, status: 200 }, data: { promise: child(id), journalTail }, kind };
      }
      if (id === ids[next]) {
        const journalTail = ids.slice(next + 1).map(child);
        return { head: { ...head, status: 200 }, data: { promise: child(id), journalTail, journalComplete: true }, kind };
      }
      return undefined;
    });
    const journal = await loadJournal("root", network, cache);
    expect(journal.length).toBe(35);
    expect([...journal.ids]).toEqual(ids);
    expect([...cache.keys()]).toEqual(ids);
    expect(reads).toEqual([
      { id: ids[preloaded], journalLimit: 32 },
      { id: ids[next], journalLimit: 32 },
    ]);
  });

  it("falls back to individual reads after a legacy server rejects the request field", async () => {
    const network = new SpyNetwork();
    await createPromise(network, "root.0", {});
    const reads: unknown[] = [];
    network.intercept(({ data }) => {
      reads.push(data);
      if ((data as { journalLimit?: number }).journalLimit) throw { status: 400 };
      return undefined;
    });
    expect((await loadJournal("root", network, new Map())).length).toBe(1);
    expect(reads).toEqual([
      { id: "root.0", journalLimit: 32 },
      { id: "root.0" },
      { id: "root.1" },
      { id: "root.d1" },
    ]);
  });

  it.each([
    ["wrong root", [child("other.1")]],
    ["gap", [child("root.2")]],
    ["duplicate", [child("root.0")]],
    ["overlong page", Array.from({ length: 32 }, (_, i) => child(`root.${i + 1}`))],
    ["malformed", null],
  ])("rejects %s without partially filling the cache", async (_, journalTail) => {
    const network = new SpyNetwork();
    network.intercept(({ kind, head }) => ({
      kind, head: { ...head, status: 200 }, data: { promise: child("root.0"), journalTail },
    }));
    const cache = new Map<string, DurablePromise>();
    await expect(loadJournal("root", network, cache)).rejects.toThrow(JournalLoadError);
    expect(cache.size).toBe(0);
  });

  it("validates every page entry before caching any record", async () => {
    const network = new SpyNetwork();
    network.intercept(({ kind, head }) => ({
      kind, head: { ...head, status: 200 },
      data: { promise: child("root.0"), journalTail: [{ ...child("root.1"), tags: { bad: "value" } }] },
    }));
    const cache = new Map<string, DurablePromise>();
    await expect(loadJournal("root", network, cache, {
      encode: defaultCodec.encode,
      decode: defaultCodec.decode,
      validateTags(tags) {
        if (tags?.["bad"]) throw new Error("forbidden tag");
      },
    })).rejects.toThrow(JournalLoadError);
    expect(cache.size).toBe(0);
  });
});
