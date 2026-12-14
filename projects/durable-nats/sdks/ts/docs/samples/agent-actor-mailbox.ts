/**
 * agent-actor-mailbox.ts
 *
 * The sender half of agent-actor-generations.ts, kept in its own module so a
 * test can drive it without starting the actor. Mirrors docs/actors.md
 * section "Slot claiming with concurrent senders".
 */
import { defaultCodec } from "@durable-nats/sdk";
import type { DurablePromise, WaitNamespace } from "@durable-nats/sdk";

/** How long a mailbox slot accepts a write before it times out. */
export const SLOT_TTL_MS = 5 * 60_000;

/** What a sender puts in a mailbox slot. */
export interface Inbound {
  msgId: string;
  text?: string;
  stop?: boolean;
}

/** A sender reused a `msgId` for a different payload. */
export class MessageIdConflictError extends Error {
  constructor(readonly msgId: string) {
    super(`msgId "${msgId}" was already delivered with a different payload`);
    this.name = "MessageIdConflictError";
  }
}

export function slotId(actorId: string, n: number): string {
  return `${actorId}/inbox/${n}`;
}

export async function getPromise(
  waits: WaitNamespace,
  id: string,
): Promise<DurablePromise | null> {
  try {
    return await waits.get(id);
  } catch {
    return null;
  }
}

function samePayload(a: Inbound, b: Inbound): boolean {
  return a.text === b.text && (a.stop === true) === (b.stop === true);
}

/**
 * Deliver `body` to the lowest free mailbox slot, at most once per `msgId`.
 *
 * `WaitNamespace` creates the external promise if needed and settles it
 * first-write-wins, so two concurrent senders can race for the same slot:
 * whoever settles first owns it.
 *
 * The slots are the dedup record. Every settled slot is read, not skipped:
 *
 * - Same `msgId`, same payload: an earlier attempt already delivered it (for
 *   example the reply was lost). Return that slot and deliver nothing.
 * - Same `msgId`, different payload: throw `MessageIdConflictError`. The
 *   first payload stays; the caller must pick a new id.
 * - Different `msgId`: the slot belongs to someone else, try the next one.
 *
 * Slots that timed out hold no message and are skipped. The scan starts at
 * slot 0 so the dedup check sees every earlier delivery.
 */
export async function send(
  waits: WaitNamespace,
  actorId: string,
  body: Inbound,
): Promise<number> {
  for (let n = 0; n < 1_000; n++) {
    const id = slotId(actorId, n);
    const existing = await getPromise(waits, id);
    if (existing && existing.state === "rejected") continue;

    const settled =
      existing && existing.state !== "pending"
        ? existing
        : await waits.resolve(id, body, { timeoutAt: Date.now() + SLOT_TTL_MS });
    if (settled.state !== "resolved") continue;

    const claimed = defaultCodec.decode(settled.value) as Inbound;
    if (claimed.msgId !== body.msgId) continue;
    if (!samePayload(claimed, body)) throw new MessageIdConflictError(body.msgId);
    return n;
  }
  throw new Error(`mailbox for ${actorId} is full`);
}
