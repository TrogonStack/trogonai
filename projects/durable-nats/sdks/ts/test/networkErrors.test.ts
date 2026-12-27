import { describe, it, expect, vi, afterEach } from "vitest";
import type { NatsConnection } from "@nats-io/transport-node";
import { NatsNetwork } from "../src/network.js";
import { ConnectNetwork } from "../src/connectNetwork.js";
import { NetworkError, isInfrastructureError } from "../src/errors.js";
import type { RequestEnvelope } from "../src/wire.js";

const te = new TextEncoder();

function env(kind: string): RequestEnvelope<{ id: string }> {
  return { kind, head: { corrId: "", version: "" }, data: { id: "p1" } };
}

function natsNetwork(nc: Partial<NatsConnection>): NatsNetwork {
  const Ctor = NatsNetwork as unknown as new (nc: NatsConnection, origin: string) => NatsNetwork;
  return new Ctor(nc as NatsConnection, "test-origin");
}

function replyingWith(payload: string): Partial<NatsConnection> {
  return {
    subscribe: (() => ({
      unsubscribe: () => undefined,
      async *[Symbol.asyncIterator]() {
        yield { data: te.encode(payload) };
      },
    })) as unknown as NatsConnection["subscribe"],
    publish: () => undefined,
  };
}

async function sendError(net: { send: NatsNetwork["send"] }): Promise<unknown> {
  try {
    await net.send(env("promise.get"));
  } catch (err) {
    return err;
  }
  throw new Error("send did not fail");
}

describe("NatsNetwork error classification", () => {
  it("classifies malformed journal tails as unrecognized replies", async () => {
    const promise = { id: "p1", state: "pending" };
    for (const journalTail of [null, {}, [null], [promise, null], [{ id: "p2" }]]) {
      const net = natsNetwork(replyingWith(JSON.stringify({
        kind: "promise.get", head: { corrId: "c", status: 200, version: "" },
        data: { promise, journalTail, journalComplete: true },
      })));
      await expect(net.send(env("promise.get"))).rejects.toMatchObject({
        name: "UnrecognizedReplyError", transport: "nats", reason: "malformed_body",
      });
    }
  });

  it("accepts the empty debug.tick result only for a tick", async () => {
    const send = (kind: string, data: unknown) => {
      const net = natsNetwork(replyingWith(JSON.stringify({
        kind, head: { corrId: "c", status: 200, version: "" }, data,
      })));
      return net.send({ kind, head: { corrId: "", version: "" }, data: { time: 100 } });
    };
    await expect(send("debug.tick", [])).resolves.toMatchObject({ data: [] });
    for (const data of [{}, [1], null]) {
      await expect(send("debug.tick", data)).rejects.toMatchObject({ reason: "malformed_body" });
    }
    await expect(send("debug.snap", [])).rejects.toMatchObject({ reason: "malformed_body" });
  });

  it("classifies a subscribe failure on a closed connection as infrastructure", async () => {
    const net = natsNetwork({
      subscribe: (() => {
        throw new Error("CONNECTION_CLOSED");
      }) as unknown as NatsConnection["subscribe"],
      publish: () => undefined,
    });
    const err = await sendError(net);
    expect(err).toBeInstanceOf(NetworkError);
    expect(isInfrastructureError(err)).toBe(true);
  });

  it("classifies a truncated reply as infrastructure", async () => {
    const err = await sendError(natsNetwork(replyingWith('{"kind":"promise.get","head":{"sta')));
    expect(err).toBeInstanceOf(NetworkError);
    expect(isInfrastructureError(err)).toBe(true);
  });

  it("classifies a reply without a status as infrastructure", async () => {
    const err = await sendError(natsNetwork(replyingWith('{"kind":"promise.get"}')));
    expect(isInfrastructureError(err)).toBe(true);
  });

  it("classifies a status 0 reply as infrastructure", async () => {
    const err = await sendError(
      natsNetwork(replyingWith('{"kind":"promise.get","head":{"corrId":"","status":0,"version":""},"data":{}}')),
    );
    expect(isInfrastructureError(err)).toBe(true);
  });

  it("keeps a 4xx reply an application error", async () => {
    const err = await sendError(
      natsNetwork(replyingWith('{"kind":"promise.get","head":{"corrId":"","status":409,"version":""},"data":{}}')),
    );
    expect(err).not.toBeInstanceOf(NetworkError);
    expect(isInfrastructureError(err)).toBe(false);
  });

  it("classifies a worker subscription failure as infrastructure", async () => {
    const net = natsNetwork({
      subscribe: (() => {
        throw new Error("CONNECTION_DRAINING");
      }) as unknown as NatsConnection["subscribe"],
    });
    await expect(net.subscribe("workers.g", () => undefined)).rejects.toBeInstanceOf(NetworkError);
  });
});

describe("ConnectNetwork error classification", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("classifies a truncated success body as infrastructure", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn().mockResolvedValue({
        ok: true,
        json: () => Promise.reject(new SyntaxError("Unexpected end of JSON input")),
      }),
    );
    const net = new ConnectNetwork(null as unknown as NatsNetwork, "http://127.0.0.1:9999", "test-origin");
    const err = await sendError(net);
    expect(err).toBeInstanceOf(NetworkError);
    expect(isInfrastructureError(err)).toBe(true);
  });
});
