import type { NatsConnection } from "@nats-io/transport-node";
import { describe, expect, it } from "vitest";
import { ConnectNetwork } from "../src/connectNetwork.js";
import { NatsNetwork, type NetworkStatus } from "../src/network.js";

/** A status feed the test pushes into, standing in for the broker client. */
class StatusFeed {
  calls = 0;
  private readonly queue: { type: string }[] = [];
  private wake: (() => void) | undefined;
  private ended = false;

  push(type: string): void {
    this.queue.push({ type });
    this.wake?.();
  }

  end(): void {
    this.ended = true;
    this.wake?.();
  }

  status(): AsyncIterable<{ type: string }> {
    this.calls += 1;
    const next = async (): Promise<IteratorResult<{ type: string }>> => {
      for (;;) {
        const value = this.queue.shift();
        if (value !== undefined) return { value, done: false };
        if (this.ended) return { value: undefined, done: true };
        await new Promise<void>((resolve) => {
          this.wake = resolve;
        });
      }
    };
    return { [Symbol.asyncIterator]: () => ({ next }) };
  }
}

function natsNetwork(feed: StatusFeed): NatsNetwork {
  const Ctor = NatsNetwork as unknown as new (nc: NatsConnection, origin: string) => NatsNetwork;
  return new Ctor({ status: () => feed.status() } as unknown as NatsConnection, "test-origin");
}

/** Let the status loop drain everything pushed so far. */
async function settle(): Promise<void> {
  for (let i = 0; i < 10; i += 1) await Promise.resolve();
}

function types(seen: NetworkStatus[]): string[] {
  return seen.map((status) => status.type);
}

describe("NatsNetwork status notifications", () => {
  for (const type of ["disconnect", "reconnecting", "reconnect", "close"] as const) {
    it(`reports a broker ${type} status as ${type}`, async () => {
      const feed = new StatusFeed();
      const seen: NetworkStatus[] = [];
      natsNetwork(feed).onStatus((status) => seen.push(status));

      feed.push(type);
      await settle();

      expect(seen).toEqual([{ type }]);
    });
  }

  it("does not report broker statuses that say nothing about the connection", async () => {
    const feed = new StatusFeed();
    const seen: NetworkStatus[] = [];
    natsNetwork(feed).onStatus((status) => seen.push(status));

    feed.push("pingTimer");
    feed.push("update");
    feed.push("reconnect");
    await settle();

    expect(types(seen)).toEqual(["reconnect"]);
  });

  it("stops reporting after the connection closes", async () => {
    const feed = new StatusFeed();
    const seen: NetworkStatus[] = [];
    natsNetwork(feed).onStatus((status) => seen.push(status));

    feed.push("close");
    feed.push("reconnect");
    await settle();

    expect(types(seen)).toEqual(["close"]);
  });

  it("reads the broker status feed once however many listeners subscribe", async () => {
    const feed = new StatusFeed();
    const net = natsNetwork(feed);
    const first: NetworkStatus[] = [];
    const second: NetworkStatus[] = [];
    net.onStatus((status) => first.push(status));
    net.onStatus((status) => second.push(status));

    feed.push("disconnect");
    await settle();

    expect(feed.calls).toBe(1);
    expect(types(first)).toEqual(["disconnect"]);
    expect(types(second)).toEqual(["disconnect"]);
  });

  it("keeps notifying other listeners when one throws", async () => {
    const feed = new StatusFeed();
    const net = natsNetwork(feed);
    const seen: NetworkStatus[] = [];
    net.onStatus(() => {
      throw new Error("listener failure");
    });
    net.onStatus((status) => seen.push(status));

    feed.push("disconnect");
    feed.push("reconnect");
    await settle();

    expect(types(seen)).toEqual(["disconnect", "reconnect"]);
  });

  it("stops notifying a listener once it unsubscribes", async () => {
    const feed = new StatusFeed();
    const seen: NetworkStatus[] = [];
    const unsubscribe = natsNetwork(feed).onStatus((status) => seen.push(status));

    feed.push("disconnect");
    await settle();
    unsubscribe();
    feed.push("reconnect");
    await settle();

    expect(types(seen)).toEqual(["disconnect"]);
  });

  it("ends quietly when the broker status feed ends", async () => {
    const feed = new StatusFeed();
    const seen: NetworkStatus[] = [];
    natsNetwork(feed).onStatus((status) => seen.push(status));

    feed.push("disconnect");
    feed.end();
    await settle();

    expect(types(seen)).toEqual(["disconnect"]);
  });
});

/** A broker network stand-in that records how often status is subscribed. */
class FakeBrokerNetwork {
  subscriptions = 0;
  private readonly listeners = new Set<(status: NetworkStatus) => void>();

  onStatus(listener: (status: NetworkStatus) => void): () => void {
    this.subscriptions += 1;
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  emit(type: NetworkStatus["type"]): void {
    for (const listener of [...this.listeners]) listener({ type });
  }
}

function connectNetwork(broker: FakeBrokerNetwork): ConnectNetwork {
  return new ConnectNetwork(broker as unknown as NatsNetwork, "http://127.0.0.1:9", "test-origin");
}

describe("ConnectNetwork status notifications", () => {
  it("forwards every broker delivery status to its listeners", async () => {
    const broker = new FakeBrokerNetwork();
    const seen: NetworkStatus[] = [];
    connectNetwork(broker).onStatus((status) => seen.push(status));
    await settle();

    broker.emit("disconnect");
    broker.emit("reconnecting");
    broker.emit("reconnect");
    broker.emit("close");

    expect(types(seen)).toEqual(["disconnect", "reconnecting", "reconnect", "close"]);
  });

  it("subscribes to the broker network once however many listeners subscribe", async () => {
    const broker = new FakeBrokerNetwork();
    const net = connectNetwork(broker);
    const first: NetworkStatus[] = [];
    const second: NetworkStatus[] = [];
    net.onStatus((status) => first.push(status));
    net.onStatus((status) => second.push(status));
    await settle();

    broker.emit("disconnect");

    expect(broker.subscriptions).toBe(1);
    expect(types(first)).toEqual(["disconnect"]);
    expect(types(second)).toEqual(["disconnect"]);
  });

  it("keeps notifying other listeners when one throws", async () => {
    const broker = new FakeBrokerNetwork();
    const net = connectNetwork(broker);
    const seen: NetworkStatus[] = [];
    net.onStatus(() => {
      throw new Error("listener failure");
    });
    net.onStatus((status) => seen.push(status));
    await settle();

    expect(() => broker.emit("disconnect")).not.toThrow();
    expect(types(seen)).toEqual(["disconnect"]);
  });

  it("stops notifying a listener once it unsubscribes", async () => {
    const broker = new FakeBrokerNetwork();
    const seen: NetworkStatus[] = [];
    const unsubscribe = connectNetwork(broker).onStatus((status) => seen.push(status));
    await settle();

    broker.emit("disconnect");
    unsubscribe();
    broker.emit("reconnect");

    expect(types(seen)).toEqual(["disconnect"]);
  });
});
