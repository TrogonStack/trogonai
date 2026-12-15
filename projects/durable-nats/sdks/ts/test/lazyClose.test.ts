import { afterEach, describe, expect, it, vi } from "vitest";
import { Client } from "../src/client.ts";
import { ConnectNetwork } from "../src/connectNetwork.ts";
import { defaultCodec } from "../src/codec.ts";
import { LocalNetwork, NatsNetwork } from "../src/network.ts";

const OPTIONS = {
  natsUrl: "nats://127.0.0.1:4222",
  httpUrl: "http://127.0.0.1:9999",
  group: "lazy-close",
  origin: "lazy-close",
};

function resolvedHttpPromise(): void {
  vi.stubGlobal("fetch", vi.fn().mockResolvedValue({
    ok: true,
    json: async () => ({
      promise: {
        id: "p",
        state: "resolved",
        param: {},
        value: defaultCodec.encode("done"),
        tags: {},
        timeoutAt: 60_000,
        createdAt: 0,
        settledAt: 1,
      },
    }),
  }));
}

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("lazy NATS cleanup", () => {
  it("closes an HTTP-only Client without making a NATS connection attempt", async () => {
    resolvedHttpPromise();
    const dial = vi.spyOn(NatsNetwork, "connect").mockRejectedValue(new Error("unexpected dial"));
    const client = await Client.connect(OPTIONS);
    expect((await client.promises.get("p")).state).toBe("resolved");

    await client.close();

    expect(dial).not.toHaveBeenCalled();
  });

  it("closes a NATS connection already used by a Client", async () => {
    resolvedHttpPromise();
    const network = new LocalNetwork();
    const close = vi.spyOn(network, "close");
    const dial = vi.spyOn(NatsNetwork, "connect")
      .mockResolvedValue(network as unknown as NatsNetwork);
    const client = await Client.connect(OPTIONS);
    const handle = await client.promises.create("p", { timeoutAt: 60_000 });
    expect(await handle.result()).toBe("done");

    await client.close();

    expect(dial).toHaveBeenCalledOnce();
    expect(close).toHaveBeenCalledOnce();
  });

  it("waits for an existing in-progress connection before closing it", async () => {
    resolvedHttpPromise();
    const network = new LocalNetwork();
    const close = vi.spyOn(network, "close");
    let connected!: (network: NatsNetwork) => void;
    const pending = new Promise<NatsNetwork>((resolve) => { connected = resolve; });
    const dial = vi.spyOn(NatsNetwork, "connect").mockReturnValue(pending);
    const client = await Client.connect(OPTIONS);
    const handle = await client.promises.create("p", { timeoutAt: 60_000 });
    expect(await handle.result()).toBe("done");
    let finished = false;
    const closing = client.close().then(() => { finished = true; });
    await Promise.resolve();
    expect(finished).toBe(false);

    connected(network as unknown as NatsNetwork);
    await closing;

    expect(dial).toHaveBeenCalledOnce();
    expect(close).toHaveBeenCalledOnce();
  });

  it("does not retry a failed lazy dial just to close the network", async () => {
    const dial = vi.spyOn(NatsNetwork, "connect").mockRejectedValue(new Error("unavailable"));
    const network = new ConnectNetwork(OPTIONS.natsUrl, OPTIONS.httpUrl, OPTIONS.origin);
    await expect(network.subscribe("workers.test", () => {})).rejects.toThrow("unavailable");

    await network.close();

    expect(dial).toHaveBeenCalledOnce();
  });

  it("closes a supplied preconnected NATS resource", async () => {
    const network = new LocalNetwork();
    const close = vi.spyOn(network, "close");
    const dial = vi.spyOn(NatsNetwork, "connect");
    const connected = new ConnectNetwork(
      network as unknown as NatsNetwork, OPTIONS.httpUrl, OPTIONS.origin,
    );

    await connected.close();

    expect(close).toHaveBeenCalledOnce();
    expect(dial).not.toHaveBeenCalled();
  });
});
