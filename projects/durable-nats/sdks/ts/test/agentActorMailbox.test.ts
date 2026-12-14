import { describe, expect, it } from "vitest";
import {
  LocalNetwork,
  PromiseNamespace,
  WaitNamespace,
  defaultCodec,
} from "../src/index.js";
import {
  MessageIdConflictError,
  send,
  slotId,
} from "../docs/samples/agent-actor-mailbox.ts";

function mailbox() {
  const network = new LocalNetwork();
  return new WaitNamespace(new PromiseNamespace(network, defaultCodec));
}

const ACTOR = "support-42";

describe("agent actor mailbox send", () => {
  it("returns the original slot when a lost-reply retry resends the same message", async () => {
    const waits = mailbox();
    expect(await send(waits, ACTOR, { msgId: "m1", text: "hello" })).toBe(0);
    expect(await send(waits, ACTOR, { msgId: "m2", text: "next" })).toBe(1);

    // m1 is retried after m2 landed: it finds slot 0, not a new slot.
    expect(await send(waits, ACTOR, { msgId: "m1", text: "hello" })).toBe(0);
    expect(await send(waits, ACTOR, { msgId: "m2", text: "next" })).toBe(1);

    // Nothing was delivered twice: slot 2 was never created.
    await expect(waits.get(slotId(ACTOR, 2))).rejects.toThrow();
    const slot0 = await waits.get(slotId(ACTOR, 0));
    expect(defaultCodec.decode(slot0.value)).toEqual({ msgId: "m1", text: "hello" });
  });

  it("refuses the same msgId with a different payload and keeps the first", async () => {
    const waits = mailbox();
    await send(waits, ACTOR, { msgId: "m1", text: "hello" });

    await expect(
      send(waits, ACTOR, { msgId: "m1", text: "something else" }),
    ).rejects.toBeInstanceOf(MessageIdConflictError);
    await expect(send(waits, ACTOR, { msgId: "m1", stop: true })).rejects.toBeInstanceOf(
      MessageIdConflictError,
    );

    const slot0 = await waits.get(slotId(ACTOR, 0));
    expect(defaultCodec.decode(slot0.value)).toEqual({ msgId: "m1", text: "hello" });
    await expect(waits.get(slotId(ACTOR, 1))).rejects.toThrow();
  });

  it("settles concurrent senders of one msgId into a single slot", async () => {
    const waits = mailbox();
    const slots = await Promise.all([
      send(waits, ACTOR, { msgId: "m1", text: "hello" }),
      send(waits, ACTOR, { msgId: "m1", text: "hello" }),
    ]);
    expect(slots).toEqual([0, 0]);
  });
});
