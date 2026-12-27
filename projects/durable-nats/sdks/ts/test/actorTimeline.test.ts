import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { Client } from "@durable-nats/sdk";
import { observeActor, readTimeline } from "../docs/samples/actor-timeline.ts";
import { Timeline } from "../docs/samples/inspect-timeline.ts";

describe("actor timeline", () => {
  it("follows the changed call and keeps each approval snapshot independent", async () => {
    const client = Client.local();
    const actor = client.actor("assistant", "alice");
    await actor.submit("chat", "private input", { invocationId: "first" });
    await actor.submit("chat", "more", { invocationId: "second" });
    const worker = client.actorWorker("assistant", { history: [] as string[], private: "hidden" })
      .register("chat", async ctx => {
        if (!ctx.checkpointIndex) {
          ctx.state.history.push("Please approve");
          await ctx.checkpoint({ sensitive: "private progress" });
          return ctx.suspend("approval-1");
        }
        ctx.state.history.push("Done");
        return "private result";
      });
    await worker.runOnce();
    const waiting = await observeActor(client, "assistant", "alice", "Worker stopped", true);
    expect(waiting.entries[0]).toMatchObject({ status: "suspended", waitId: "approval-1", checkpointIndex: 1 });
    await actor.resume("first", { waitId: "approval-1", value: "approve" });
    await worker.runOnce();
    const done = await observeActor(client, "assistant", "alice", "Worker replaced", true);
    const timeline = new Timeline([waiting, done]);
    const screen = () => timeline.screen(80, 24, false);
    expect(screen()).toContain("approval-1");
    expect(screen()).not.toContain("Done");
    timeline.move("down");
    expect(screen()).toContain("second   [queued]");
    timeline.move("right");
    expect(screen()).toContain("first   [succeeded]");
    expect(screen()).toContain("Done");
    expect(JSON.stringify([waiting, done])).not.toMatch(/private|hidden|turnToken|resumeValue/);
    timeline.move("left");
    expect(screen()).toContain("approval-1");
    expect((await actor.get("second")).status).toBe("queued");
  });

  it("reads subsequent pages without requesting the actor state by default", async () => {
    const client = Client.local();
    const actor = client.actor("assistant", "alice");
    for (let i = 0; i < 101; i++) await actor.submit("chat", "hello", { invocationId: String(i) });
    const frame = await observeActor(client, "assistant", "alice", "Check", false);
    expect(frame.entries).toHaveLength(101);
    expect(frame.entries.at(-1)?.invocationId).toBe("100");
    expect(frame.messages).toBeUndefined();
  });

  it("projects only chat text and tool names, and neutralizes terminal control characters", async () => {
    const client = Client.local();
    await client.actor("agent", "bob").submit("chat", "begin", { invocationId: "start" });
    await client.actorWorker("agent", { messages: [] as unknown[] }).register("chat", async ctx => {
      ctx.state.messages.push(
        { role: "assistant", content: "", tool_calls: [{ function: { name: "reserve", arguments: "hidden" } }] },
        { role: "tool", content: "\x1b[2Jreceipt\r\n", debug: "hidden" },
      );
      return "ok";
    }).runOnce();
    const frame = await observeActor(client, "agent", "bob", "Response", true);
    const screen = new Timeline([frame]).screen(80, 24, true);
    expect(screen).toContain("reserve");
    expect(screen).toContain("receipt");
    expect(screen).not.toContain("\x1b[2J");
    expect(JSON.stringify(frame)).not.toContain("hidden");
  });

  it("rejects a broken capture and identifies its line without printing the payload", () => {
    const dir = mkdtempSync(join(tmpdir(), "actor-timeline-"));
    try {
      const path = join(dir, "test.jsonl");
      const sample = { name: "a", key: "k", entries: [], event: "Empty", at: new Date().toISOString() };
      writeFileSync(path, JSON.stringify(sample) + "\n");
      expect(readTimeline(path)).toEqual([sample]);
      writeFileSync(path, JSON.stringify(sample) + "\nprivate-data");
      expect(() => readTimeline(path)).toThrow(/^Invalid timeline snapshot on line 2$/);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});
