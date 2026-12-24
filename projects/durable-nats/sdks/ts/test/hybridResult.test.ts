/**
 * hybridResult.test.ts
 *
 * Verifies that Handle.result() resolves via polling when the listener path
 * is registered but no unblock is ever delivered. Polling is the authoritative
 * backstop: a lost push must not cause result() to fail or hang.
 */

import { describe, it, expect } from "vitest";
import { LocalNetwork } from "../src/network.js";
import type { Network } from "../src/network.js";
import type { RequestEnvelope, ResponseEnvelope } from "../src/wire.js";
import { Handle } from "../src/client.js";
import { PromiseNamespace } from "../src/client.js";
import { defaultCodec } from "../src/codec.js";

/**
 * Wraps LocalNetwork but silently drops all messages delivered to inbox
 * subjects (those matching _INBOX.workflow.*), simulating a lost unblock push.
 */
class SuppressedUnblockNetwork implements Network {
  private readonly inner: LocalNetwork;
  private readonly droppedInboxes = new Set<string>();

  constructor(inner: LocalNetwork) {
    this.inner = inner;
  }

  async send<D, R>(env: RequestEnvelope<D>): Promise<ResponseEnvelope<R>> {
    return this.inner.send<D, R>(env);
  }

  async subscribe(subject: string, cb: (raw: Uint8Array) => void): Promise<() => void> {
    if (subject.startsWith("_INBOX.workflow.")) {
      this.droppedInboxes.add(subject);
      // Subscribe internally so register_listener can complete, but never
      // deliver the message to cb.
      const innerUnsub = await this.inner.subscribe(subject, (_raw) => {
        // Drop all unblock messages for this inbox.
      });
      return () => {
        this.droppedInboxes.delete(subject);
        innerUnsub();
      };
    }
    return this.inner.subscribe(subject, cb);
  }

  async publish(subject: string, data: Uint8Array): Promise<void> {
    return this.inner.publish(subject, data);
  }

  async close(): Promise<void> {
    return this.inner.close();
  }
}

describe("Handle.result() hybrid polling backstop", () => {
  it("resolves via polling when listener is registered but unblock is never delivered", async () => {
    const localNet = new LocalNetwork();
    const net = new SuppressedUnblockNetwork(localNet);
    const codec = defaultCodec;
    const promisesNs = new PromiseNamespace(net, codec);

    // Create the durable promise.
    const handle = await promisesNs.create("hybrid-test-1", {
      timeoutAt: Date.now() + 60_000,
      param: undefined,
    }) as Handle<string>;

    // Settle the underlying promise directly via the inner LocalNetwork so
    // the polling leg can detect it. The SuppressedUnblockNetwork forwards
    // send() calls to LocalNetwork, so settling via promisesNs.resolve() works.
    setTimeout(async () => {
      await promisesNs.resolve("hybrid-test-1", "polled-result");
    }, 600);

    const result = await handle.result();
    expect(result).toBe("polled-result");
  });

  it("resolves via listener fast path when unblock is delivered (normal LocalNetwork)", async () => {
    const net = new LocalNetwork();
    const codec = defaultCodec;
    const promisesNs = new PromiseNamespace(net, codec);

    const handle = await promisesNs.create("hybrid-test-2", {
      timeoutAt: Date.now() + 60_000,
      param: undefined,
    }) as Handle<string>;

    setTimeout(async () => {
      await promisesNs.resolve("hybrid-test-2", "fast-result");
    }, 50);

    const result = await handle.result();
    expect(result).toBe("fast-result");
  });

  it("resolves immediately when promise is already settled at registration time", async () => {
    const net = new LocalNetwork();
    const codec = defaultCodec;
    const promisesNs = new PromiseNamespace(net, codec);

    const handle = await promisesNs.create("hybrid-test-3", {
      timeoutAt: Date.now() + 60_000,
    }) as Handle<number>;

    await promisesNs.resolve("hybrid-test-3", 42);

    const result = await handle.result();
    expect(result).toBe(42);
  });

  it("rejects when promise is settled as rejected", async () => {
    const net = new LocalNetwork();
    const codec = defaultCodec;
    const promisesNs = new PromiseNamespace(net, codec);

    const handle = await promisesNs.create("hybrid-test-4", {
      timeoutAt: Date.now() + 60_000,
    }) as Handle<never>;

    setTimeout(async () => {
      await promisesNs.reject("hybrid-test-4", { message: "boom" });
    }, 50);

    await expect(handle.result()).rejects.toThrow();
  });
});
