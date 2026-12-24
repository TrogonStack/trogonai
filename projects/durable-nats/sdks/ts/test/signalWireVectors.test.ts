import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { SignalNamespace } from "../src/index.js";
import type { Codec } from "../src/codec.js";
import type { Network } from "../src/network.js";
import {
  VERSION,
  type RequestEnvelope,
  type ResponseEnvelope,
  type SignalReceipt,
  type Value,
} from "../src/wire.js";

const __dirname = dirname(fileURLToPath(import.meta.url));
const vectors = JSON.parse(
  readFileSync(join(__dirname, "../../../conformance/wire_vectors.json"), "utf8"),
).signalVectors as SignalVector[];

interface SignalVector {
  id: string;
  steps: Array<{
    kind: string;
    data: Record<string, unknown>;
    expect: Record<string, unknown>;
  }>;
}

interface StoredMessage {
  receipt: SignalReceipt;
  payload: Value;
}

interface Inbox {
  id: string;
  state: "open" | "terminal";
  activeGeneration: number;
  generationTask: string | undefined;
  capacity: number;
  signalCapacity: number;
  nextSequence: Map<string, number>;
  dedupe: Map<string, { receipt: SignalReceipt; payloadHash: string }>;
  messages: Map<string, StoredMessage>;
  index: Map<string, Map<number, string>>;
  queued: number;
  queuedBySignal: Map<string, number>;
  assignments: Map<string, string>;
  receiveCursor: Map<string, number>;
}

const NOW = 1_700_000_000_000;

// Signal wire vectors carry opaque Value payloads, not codec-encoded JSON.
const valueCodec: Codec = {
  encode: (value) => value as Value,
  decode: (value) => value,
};

function key(signal: string, messageId: string): string {
  return `${signal}\u0000${messageId}`;
}

function assignmentKey(generation: number, signal: string, cursor: number): string {
  return `${generation}\u0000${signal}\u0000${cursor}`;
}

function hash(payload: Value): string {
  return JSON.stringify({
    headers: payload.headers ?? {},
    data: payload.data ?? "",
  });
}

function receiptOf(
  inbox: Inbox,
  stored: { receipt: SignalReceipt; payloadHash: string },
): SignalReceipt {
  return { ...stored.receipt };
}

/**
 * Minimal in-memory implementation of the engine's signal inbox contract,
 * used only to replay the shared signal wire vectors through the SDK API.
 */
class SignalVectorNetwork implements Network {
  readonly inboxes = new Map<string, Inbox>();

  private inbox(id: string): Inbox {
    let inbox = this.inboxes.get(id);
    if (!inbox) {
      inbox = {
        id,
        state: "open",
        activeGeneration: 0,
        generationTask: undefined,
        capacity: 1024,
        signalCapacity: 256,
        nextSequence: new Map(),
        dedupe: new Map(),
        messages: new Map(),
        index: new Map(),
        queued: 0,
        queuedBySignal: new Map(),
        assignments: new Map(),
        receiveCursor: new Map(),
      };
      this.inboxes.set(id, inbox);
    }
    return inbox;
  }

  private fail(kind: string, status: number, data: unknown): never {
    const response: ResponseEnvelope<unknown> = {
      kind,
      head: { corrId: "corr", status, version: VERSION },
      data,
    };
    throw Object.assign(new Error(`signal vector status ${status}`), { response });
  }

  private ok<D>(kind: string, data: D): ResponseEnvelope<D> {
    return { kind, head: { corrId: "corr", status: 200, version: VERSION }, data };
  }

  async send<D, R>(env: RequestEnvelope<D>): Promise<ResponseEnvelope<R>> {
    const data = env.data as Record<string, unknown>;
    switch (env.kind) {
      case "signal.send":
        return this.sendSignal(data) as unknown as ResponseEnvelope<R>;
      case "signal.receive":
        return this.receive(data) as unknown as ResponseEnvelope<R>;
      case "signal.bind":
        return this.bind(data) as unknown as ResponseEnvelope<R>;
      case "signal.receipt":
        return this.receipt(data) as unknown as ResponseEnvelope<R>;
      case "signal.close":
        return this.closeInbox(data) as unknown as ResponseEnvelope<R>;
      default:
        throw new Error(`unexpected kind ${env.kind}`);
    }
  }

  private sendSignal(data: Record<string, unknown>): ResponseEnvelope<unknown> {
    const kind = "signal.send";
    const inboxId = data["inbox"] as string;
    const signal = data["signal"] as string;
    const messageId = data["messageId"] as string;
    const payload = (data["payload"] as Value | undefined) ?? {};
    const timeoutAt = data["timeoutAt"] as number | undefined;
    const generation = data["generation"] as number | undefined;
    if ((timeoutAt !== undefined && timeoutAt < 0) || generation === 0) {
      this.fail(kind, 400, "bad request");
    }
    const messageKey = key(signal, messageId);
    const payloadHash = hash(payload);
    const existing = this.inbox(inboxId);
    const dedupe = existing.dedupe.get(messageKey);
    if (dedupe) {
      if (dedupe.payloadHash === payloadHash) {
        return this.ok(kind, {
          receipt: receiptOf(existing, dedupe),
          duplicate: true,
          activeGeneration: existing.activeGeneration,
        });
      }
      this.fail(kind, 409, {
        code: "conflict",
        message: "message id already accepted with a different payload",
        receipt: receiptOf(existing, dedupe),
      });
    }
    if (existing.state === "terminal") {
      this.fail(kind, 409, {
        code: "workflow_finished",
        message: "logical workflow is terminal",
        activeGeneration: existing.activeGeneration,
      });
    }
    if (
      generation !== undefined &&
      existing.activeGeneration !== 0 &&
      generation !== existing.activeGeneration
    ) {
      this.fail(kind, 409, {
        code: "generation_closed",
        message: "generation is not active",
        activeGeneration: existing.activeGeneration,
      });
    }
    if (timeoutAt !== undefined && timeoutAt <= NOW) {
      this.fail(kind, 410, {
        code: "expired",
        message: "signal deadline has passed",
      });
    }
    if (data["inboxCapacity"] !== undefined) {
      existing.capacity = data["inboxCapacity"] as number;
    }
    if (data["signalCapacity"] !== undefined) {
      existing.signalCapacity = data["signalCapacity"] as number;
    }
    if (existing.activeGeneration === 0 && generation !== undefined) {
      existing.activeGeneration = generation;
    }
    const signalQueued = existing.queuedBySignal.get(signal) ?? 0;
    if (existing.queued >= existing.capacity || signalQueued >= existing.signalCapacity) {
      this.fail(kind, 429, {
        code: "inbox_full",
        message: "signal inbox is full",
        retryable: true,
        activeGeneration: existing.activeGeneration,
      });
    }
    const sequence = existing.nextSequence.get(signal) ?? 1;
    existing.nextSequence.set(signal, sequence + 1);
    const receipt: SignalReceipt = {
      inbox: inboxId,
      signal,
      messageId,
      sequence,
      state: "accepted",
      payloadHash,
      ...(timeoutAt !== undefined ? { timeoutAt } : {}),
      acceptedAt: NOW,
      deliveryCount: 0,
      generation: generation ?? existing.activeGeneration,
    };
    existing.messages.set(messageKey, { receipt, payload });
    existing.dedupe.set(messageKey, { receipt, payloadHash });
    const index = existing.index.get(signal) ?? new Map<number, string>();
    index.set(sequence, messageKey);
    existing.index.set(signal, index);
    existing.queued += 1;
    existing.queuedBySignal.set(signal, signalQueued + 1);
    return this.ok(kind, {
      receipt: { ...receipt },
      duplicate: false,
      activeGeneration: existing.activeGeneration,
    });
  }

  private receive(data: Record<string, unknown>): ResponseEnvelope<unknown> {
    const kind = "signal.receive";
    const inboxId = data["inbox"] as string;
    const signal = data["signal"] as string;
    const generation = (data["generation"] as number | undefined) ?? 0;
    const cursor = (data["cursor"] as number | undefined) ?? 0;
    const wait = data["wait"] === true;
    if (generation === 0 || (wait && data["taskId"] === undefined)) {
      this.fail(kind, 400, "bad request");
    }
    const inbox = this.inbox(inboxId);
    if (inbox.state === "terminal") {
      this.fail(kind, 409, {
        code: "workflow_finished",
        message: "logical workflow is terminal",
        activeGeneration: inbox.activeGeneration,
      });
    }
    const current = inbox.activeGeneration;
    const effectiveGeneration = data["generation"] === undefined
      ? current === 0
        ? 1
        : current
      : generation;
    if (current === 0) {
      inbox.activeGeneration = effectiveGeneration;
      inbox.generationTask = data["taskId"] as string | undefined;
    } else if (effectiveGeneration > current) {
      if (data["taskId"] === undefined) this.fail(kind, 400, "bad request");
      inbox.activeGeneration = effectiveGeneration;
      inbox.generationTask = data["taskId"] as string;
    } else if (effectiveGeneration < current) {
      if (!inbox.assignments.has(assignmentKey(effectiveGeneration, signal, cursor))) {
        this.fail(kind, 409, {
          code: "generation_closed",
          message: "generation is not active",
          activeGeneration: current,
        });
      }
    } else if (inbox.generationTask === undefined && data["taskId"] !== undefined) {
      inbox.generationTask = data["taskId"] as string;
    }

    const assignment = assignmentKey(effectiveGeneration, signal, cursor);
    const assigned = inbox.assignments.get(assignment);
    if (assigned !== undefined) {
      const message = inbox.messages.get(assigned);
      if (message) {
        return this.ok(kind, {
          message: { ...message.receipt, payload: message.payload },
          waiting: false,
          replay: true,
          activeGeneration: inbox.activeGeneration,
        });
      }
      const dedupe = inbox.dedupe.get(assigned);
      if (dedupe) {
        return this.ok(kind, {
          message: null,
          receipt: receiptOf(inbox, dedupe),
          compacted: true,
          replay: true,
          activeGeneration: inbox.activeGeneration,
        });
      }
      inbox.assignments.delete(assignment);
    }

    const next = inbox.receiveCursor.get(signal) ?? 1;
    let newCursor = next;
    let found: string | undefined;
    const index = inbox.index.get(signal);
    if (index) {
      for (const [sequence, messageKey] of [...index.entries()].sort((a, b) => a[0] - b[0])) {
        if (sequence < next) continue;
        newCursor = sequence + 1;
        const candidate = inbox.messages.get(messageKey);
        if (candidate && candidate.receipt.state === "accepted") {
          found = messageKey;
          break;
        }
      }
      inbox.receiveCursor.set(signal, newCursor);
    }
    if (found !== undefined) {
      const stored = inbox.messages.get(found)!;
      stored.receipt = {
        ...stored.receipt,
        state: "delivered",
        deliveredAt: NOW,
        deliveryCount: stored.receipt.deliveryCount + 1,
      };
      const dedupe = inbox.dedupe.get(found);
      if (dedupe) {
        dedupe.receipt = {
          ...dedupe.receipt,
          state: "delivered",
          deliveredAt: NOW,
          deliveryCount: stored.receipt.deliveryCount,
        };
      }
      inbox.assignments.set(assignment, found);
      inbox.queued = Math.max(0, inbox.queued - 1);
      inbox.queuedBySignal.set(
        signal,
        Math.max(0, (inbox.queuedBySignal.get(signal) ?? 0) - 1),
      );
      return this.ok(kind, {
        message: { ...stored.receipt, payload: stored.payload },
        waiting: false,
        replay: false,
        activeGeneration: inbox.activeGeneration,
      });
    }
    return this.ok(kind, {
      message: null,
      waiting: wait,
      replay: false,
      activeGeneration: inbox.activeGeneration,
    });
  }

  private bind(data: Record<string, unknown>): ResponseEnvelope<unknown> {
    const kind = "signal.bind";
    const inboxId = data["inbox"] as string;
    const generation = data["generation"] as number;
    const taskId = data["taskId"] as string;
    if (generation === 0 || !inboxId || !taskId) this.fail(kind, 400, "bad request");
    const inbox = this.inbox(inboxId);
    if (inbox.state === "terminal") {
      this.fail(kind, 409, {
        code: "workflow_finished",
        message: "logical workflow is terminal",
        activeGeneration: inbox.activeGeneration,
      });
    }
    if (generation < inbox.activeGeneration) {
      this.fail(kind, 409, {
        code: "generation_closed",
        message: "generation is not active",
        activeGeneration: inbox.activeGeneration,
      });
    }
    if (generation > inbox.activeGeneration) {
      inbox.activeGeneration = generation;
      inbox.generationTask = taskId;
    } else if (inbox.generationTask === undefined) {
      inbox.generationTask = taskId;
    } else if (inbox.generationTask !== taskId) {
      this.fail(kind, 409, {
        code: "conflict",
        message: "generation is bound to a different task",
        activeGeneration: inbox.activeGeneration,
        taskId: inbox.generationTask,
      });
    }
    return this.ok(kind, {
      inbox: inboxId,
      activeGeneration: inbox.activeGeneration,
      taskId,
    });
  }

  private receipt(data: Record<string, unknown>): ResponseEnvelope<unknown> {
    const kind = "signal.receipt";
    const inbox = this.inboxes.get(data["inbox"] as string);
    const stored = inbox?.dedupe.get(key(data["signal"] as string, data["messageId"] as string));
    if (!inbox || !stored) this.fail(kind, 404, "not found");
    return this.ok(kind, {
      receipt: receiptOf(inbox, stored),
      activeGeneration: inbox.activeGeneration,
    });
  }

  private closeInbox(data: Record<string, unknown>): ResponseEnvelope<unknown> {
    const kind = "signal.close";
    const inboxId = data["inbox"] as string;
    const inbox = this.inboxes.get(inboxId);
    if (!inbox) this.fail(kind, 404, "not found");
    inbox.state = "terminal";
    inbox.messages.clear();
    inbox.index.clear();
    inbox.assignments.clear();
    inbox.queued = 0;
    inbox.queuedBySignal.clear();
    return this.ok(kind, { inbox: inboxId, state: "terminal" });
  }

  subscribe(): Promise<() => void> {
    return Promise.reject(new Error("not used"));
  }

  publish(): Promise<void> {
    return Promise.reject(new Error("not used"));
  }

  close(): Promise<void> {
    return Promise.resolve();
  }
}

function errorCode(error: unknown): string | undefined {
  const response = (error as { response?: ResponseEnvelope<{ code?: string }> }).response;
  return response?.data?.code;
}

describe("signal wire vectors", () => {
  for (const vector of vectors) {
    it(vector.id, async () => {
      const network = new SignalVectorNetwork();
      const signals = new SignalNamespace(network, valueCodec);
      for (const step of vector.steps) {
        const data = step.data;
        const expected = step.expect;
        const status = expected["status"] as number;
        try {
          if (step.kind === "signal.send") {
            const result = await signals.send({
              inbox: data["inbox"] as string,
              signal: data["signal"] as string,
              messageId: data["messageId"] as string,
              ...(data["payload"] !== undefined
                ? { payload: data["payload"] as Value }
                : {}),
              ...(data["timeoutAt"] !== undefined
                ? { timeoutAt: data["timeoutAt"] as number }
                : {}),
              ...(data["generation"] !== undefined
                ? { generation: data["generation"] as number }
                : {}),
              ...(data["inboxCapacity"] !== undefined
                ? { inboxCapacity: data["inboxCapacity"] as number }
                : {}),
              ...(data["signalCapacity"] !== undefined
                ? { signalCapacity: data["signalCapacity"] as number }
                : {}),
            });
            expect(status).toBe(200);
            expect(result.receipt.sequence).toBe(expected["sequence"]);
            if (expected["state"] !== undefined) {
              expect(result.receipt.state).toBe(expected["state"]);
            }
            if (expected["duplicate"] !== undefined) {
              expect(result.duplicate).toBe(expected["duplicate"]);
            }
            if (expected["activeGeneration"] !== undefined) {
              expect(result.activeGeneration).toBe(expected["activeGeneration"]);
            }
          } else if (step.kind === "signal.receive") {
            const result = await signals.receive({
              inbox: data["inbox"] as string,
              signal: data["signal"] as string,
              ...(data["generation"] !== undefined
                ? { generation: data["generation"] as number }
                : {}),
              ...(data["cursor"] !== undefined
                ? { cursor: data["cursor"] as number }
                : {}),
              ...(data["wait"] !== undefined ? { wait: data["wait"] as boolean } : {}),
            });
            expect(status).toBe(200);
            if (expected["message"] === "null") {
              expect(result.message).toBeNull();
            } else {
              expect(result.message).not.toBeNull();
              if (expected["sequence"] !== undefined) {
                expect(result.message?.receipt.sequence).toBe(expected["sequence"]);
              }
              if (expected["payload"] !== undefined) {
                expect(result.message?.payload).toEqual({
                  data: expected["payload"],
                });
              }
              if (expected["deliveryCount"] !== undefined) {
                expect(result.message?.receipt.deliveryCount).toBe(
                  expected["deliveryCount"],
                );
              }
            }
            if (expected["waiting"] !== undefined) {
              expect(result.waiting).toBe(expected["waiting"]);
            }
            if (expected["replay"] !== undefined) {
              expect(result.replay).toBe(expected["replay"]);
            }
            if (expected["activeGeneration"] !== undefined) {
              expect(result.activeGeneration).toBe(expected["activeGeneration"]);
            }
          } else if (step.kind === "signal.bind") {
            const result = await signals.bind({
              inbox: data["inbox"] as string,
              generation: data["generation"] as number,
              taskId: data["taskId"] as string,
            });
            expect(status).toBe(200);
            if (expected["activeGeneration"] !== undefined) {
              expect(result.activeGeneration).toBe(expected["activeGeneration"]);
            }
            if (expected["taskId"] !== undefined) {
              expect(result.taskId).toBe(expected["taskId"]);
            }
          } else if (step.kind === "signal.receipt") {
            const result = await signals.receipt({
              inbox: data["inbox"] as string,
              signal: data["signal"] as string,
              messageId: data["messageId"] as string,
            });
            expect(status).toBe(200);
            expect(result.receipt.sequence).toBe(expected["sequence"]);
            if (expected["state"] !== undefined) {
              expect(result.receipt.state).toBe(expected["state"]);
            }
          } else if (step.kind === "signal.close") {
            const result = await signals.close({ inbox: data["inbox"] as string });
            expect(status).toBe(200);
            expect(result.state).toBe(expected["inboxState"]);
            const inbox = network.inboxes.get(data["inbox"] as string);
            expect(inbox?.messages.size).toBe(expected["messages"]);
          } else {
            throw new Error(`unknown signal kind ${step.kind}`);
          }
        } catch (error) {
          if (error instanceof Error && error.name === "AssertionError") throw error;
          if (vector.id === "bind-rejects-generation-zero") {
            expect(error).toBeInstanceOf(RangeError);
            expect((error as Error).message).toContain("positive integer");
            expect(network.inboxes.size).toBe(0);
            continue;
          }
          expect(status).toBeGreaterThanOrEqual(400);
          const response = (error as { response?: ResponseEnvelope<unknown> }).response;
          expect(response?.head.status).toBe(status);
          if (expected["code"] !== undefined) {
            expect(errorCode(error)).toBe(expected["code"]);
          }
          if (expected["activeGeneration"] !== undefined) {
            expect(
              (response?.data as { activeGeneration?: number } | undefined)
                ?.activeGeneration,
            ).toBe(expected["activeGeneration"]);
          }
        }
      }
    });
  }
});
