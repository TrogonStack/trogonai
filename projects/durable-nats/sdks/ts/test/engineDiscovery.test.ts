import { afterEach, describe, expect, it, vi } from "vitest";
import {
  Client,
  ConnectNetwork,
  ENGINE_INFO_CAPABILITY,
  ENGINE_INFO_SCOPE,
  EngineIncompatibleError,
  EngineUnavailableError,
  NetworkError,
  VERSION,
  Worker,
  discoverEngine,
  type EngineInfo,
  type Network,
  type NetworkRequestOptions,
  type RequestEnvelope,
  type ResponseEnvelope,
} from "../src/index.js";
import { Constant } from "../src/retry.js";

const ORIGIN = "discovery-test";
const BASE_URL = "http://127.0.0.1:9999";

function engineInfo(capabilities: string[] = [ENGINE_INFO_CAPABILITY]): EngineInfo {
  return {
    protocolVersion: VERSION,
    engineVersion: "0.1.0",
    instanceId: "engine-test-instance",
    capabilities,
    scope: ENGINE_INFO_SCOPE,
  };
}

function response(data: unknown): ResponseEnvelope<unknown> {
  return {
    kind: "engine.info",
    head: { corrId: "corr", status: 200, version: VERSION },
    data,
  };
}

function serverError(status: number, data: unknown = "request failed"): Error {
  return Object.assign(new Error(`server error: status ${status}`), {
    response: {
      kind: "engine.info",
      head: { corrId: "corr", status, version: VERSION },
      data,
    },
  });
}

class FakeNetwork implements Network {
  sendCalls = 0;
  subscribeCalls = 0;

  constructor(
    private readonly handler: (
      env: RequestEnvelope<unknown>,
      options?: NetworkRequestOptions,
    ) => Promise<ResponseEnvelope<unknown>>,
  ) {}

  async send<D, R>(
    env: RequestEnvelope<D>,
    options?: NetworkRequestOptions,
  ): Promise<ResponseEnvelope<R>> {
    this.sendCalls++;
    return await this.handler(env as RequestEnvelope<unknown>, options) as ResponseEnvelope<R>;
  }

  async subscribe(_subject: string, _cb: (raw: Uint8Array) => void): Promise<() => void> {
    this.subscribeCalls++;
    return () => undefined;
  }

  async publish(_subject: string, _data: Uint8Array): Promise<void> {}

  async close(): Promise<void> {}
}

function connectNetwork(nats?: unknown): ConnectNetwork {
  return new ConnectNetwork(
    (nats ?? {}) as import("../src/network.js").NatsNetwork,
    BASE_URL,
    ORIGIN,
  );
}

function mockFetchOk(body: unknown): ReturnType<typeof vi.fn> {
  const fetchMock = vi.fn().mockResolvedValue({
    ok: true,
    status: 200,
    json: () => Promise.resolve(body),
  });
  vi.stubGlobal("fetch", fetchMock);
  return fetchMock;
}

function mockFetchError(status: number, body: unknown): ReturnType<typeof vi.fn> {
  const fetchMock = vi.fn().mockResolvedValue({
    ok: false,
    status,
    json: () => Promise.resolve(body),
  });
  vi.stubGlobal("fetch", fetchMock);
  return fetchMock;
}

describe("engine discovery", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
    vi.useRealTimers();
  });

  it("returns the responding instance contract", async () => {
    const network = new FakeNetwork(async () => response(engineInfo()));

    const info = await discoverEngine(network, { retry: false });

    expect(info).toEqual(engineInfo());
    expect(network.sendCalls).toBe(1);
  });

  it("is exposed through Client.engineInfo over Connect", async () => {
    const fetchMock = mockFetchOk(engineInfo());
    const client = await Client.connect({
      natsUrl: "nats://127.0.0.1:1",
      httpUrl: BASE_URL,
      group: "discovery",
      origin: ORIGIN,
    });

    const info = await client.engineInfo({ retry: false });

    expect(info).toEqual(engineInfo());
    const [url, init] = fetchMock.mock.calls[0]!;
    expect(url).toBe(`${BASE_URL}/durable_nats.v1.EngineService/Info`);
    expect(JSON.parse((init as RequestInit).body as string)).toEqual({ origin: ORIGIN });
    await client.close();
  });

  it("uses the NATS request path when transport is nats", async () => {
    const nats = {
      send: vi.fn(async () => response(engineInfo())),
    };
    const network = connectNetwork(nats);

    const info = await discoverEngine(network, { transport: "nats", retry: false });

    expect(info).toEqual(engineInfo());
    expect(nats.send).toHaveBeenCalledOnce();
  });

  it("maps a NATS bad request to a typed incompatibility", async () => {
    const network = new FakeNetwork(async () => {
      throw serverError(400, "bad request");
    });

    const error = await discoverEngine(network, { retry: false }).catch((caught: unknown) => caught);

    expect(error).toBeInstanceOf(EngineIncompatibleError);
    expect((error as EngineIncompatibleError).status).toBe(400);
  });

  it("maps an unimplemented Connect endpoint to a typed incompatibility", async () => {
    const fetchMock = mockFetchError(501, {});
    const network = connectNetwork();

    const error = await discoverEngine(network, { retry: false }).catch((caught: unknown) => caught);

    expect(error).toBeInstanceOf(EngineIncompatibleError);
    expect((error as EngineIncompatibleError).status).toBe(501);
    expect(fetchMock).toHaveBeenCalledOnce();
  });

  it("retries a transient Connect response and recovers", async () => {
    const fetchMock = vi.fn()
      .mockResolvedValueOnce({
        ok: false,
        status: 503,
        json: () => Promise.resolve({ code: "unavailable", message: "retry later" }),
      })
      .mockResolvedValueOnce({
        ok: true,
        status: 200,
        json: () => Promise.resolve(engineInfo()),
      });
    vi.stubGlobal("fetch", fetchMock);

    const info = await discoverEngine(connectNetwork(), {
      retry: new Constant({ maxAttempts: 2, delayMs: 0 }),
    });

    expect(info).toEqual(engineInfo());
    expect(fetchMock).toHaveBeenCalledTimes(2);
  });

  it("retries transient discovery failures and recovers", async () => {
    let attempts = 0;
    const network = new FakeNetwork(async () => {
      attempts++;
      if (attempts === 1) throw serverError(429, "rate limited");
      if (attempts === 2) throw new NetworkError("connection reset");
      return response(engineInfo());
    });

    const info = await discoverEngine(network, {
      retry: new Constant({ maxAttempts: 3, delayMs: 0 }),
    });

    expect(info).toEqual(engineInfo());
    expect(attempts).toBe(3);
  });

  it("preserves access denial without retrying", async () => {
    const denied = serverError(403, "access denied");
    const network = new FakeNetwork(async () => {
      throw denied;
    });

    const error = await discoverEngine(network, {
      retry: new Constant({ maxAttempts: 3, delayMs: 0 }),
    }).catch((caught: unknown) => caught);

    expect(error).toBe(denied);
    expect(network.sendCalls).toBe(1);
  });

  it("preserves Connect access denial without retrying", async () => {
    const fetchMock = mockFetchError(403, {
      code: "permission_denied",
      message: "access denied",
    });

    const error = await discoverEngine(connectNetwork(), {
      retry: new Constant({ maxAttempts: 3, delayMs: 0 }),
    }).catch((caught: unknown) => caught);

    expect(error).toMatchObject({ message: "server error: status 403" });
    expect(fetchMock).toHaveBeenCalledOnce();
  });

  it("honors a caller deadline", async () => {
    const network = new FakeNetwork(() => new Promise(() => undefined));

    const error = await discoverEngine(network, {
      timeoutMs: 10,
      retry: false,
    }).catch((caught: unknown) => caught);

    expect(error).toBeInstanceOf(EngineUnavailableError);
    expect((error as Error).message).toMatch(/timed out/i);
  });

  it("honors caller abort and leaves no retry timer", async () => {
    vi.useFakeTimers();
    const controller = new AbortController();
    const network = new FakeNetwork(async () => {
      throw new NetworkError("temporarily unavailable");
    });

    const pending = discoverEngine(network, {
      signal: controller.signal,
      retry: new Constant({ maxAttempts: 3, delayMs: 1_000 }),
    });
    await vi.advanceTimersByTimeAsync(0);
    controller.abort();

    const error = await pending.catch((caught: unknown) => caught);
    expect(error).toMatchObject({ name: "AbortError" });
    expect(network.sendCalls).toBe(1);
    expect(vi.getTimerCount()).toBe(0);
  });
});

describe("worker engine admission", () => {
  it("does not probe discovery for a default worker", async () => {
    const network = new FakeNetwork(async () => {
      throw new Error("discovery must not be called");
    });
    const worker = Worker.createLocal(network, "plain", "pid");
    let called = false;
    worker.register("user", () => {
      called = true;
    });

    await worker.start();

    expect(network.sendCalls).toBe(0);
    expect(network.subscribeCalls).toBe(1);
    expect(worker.engineInfo).toBeUndefined();
    expect(called).toBe(false);
    await worker.stop();
  });

  it("admits a worker when the required capability is present", async () => {
    const network = new FakeNetwork(async () => response(engineInfo()));
    const worker = Worker.createLocal(network, "gated", "pid", {
      requiredCapabilities: [ENGINE_INFO_CAPABILITY],
    });
    worker.register("user", () => undefined);

    await worker.start();

    expect(network.sendCalls).toBe(1);
    expect(network.subscribeCalls).toBe(1);
    expect(worker.engineInfo).toEqual(engineInfo());
    await worker.stop();
  });

  it("refuses a missing required capability before subscription or user code", async () => {
    const network = new FakeNetwork(async () => response(engineInfo([])));
    const worker = Worker.createLocal(network, "gated", "pid", {
      requiredCapabilities: ["engine.recovery.v1"],
    });
    let called = false;
    worker.register("user", () => {
      called = true;
    });

    const error = await worker.start().catch((caught: unknown) => caught);

    expect(error).toBeInstanceOf(EngineIncompatibleError);
    expect((error as EngineIncompatibleError).missingCapabilities).toEqual(["engine.recovery.v1"]);
    expect((error as EngineIncompatibleError).engineInfo).toEqual(engineInfo([]));
    expect(network.subscribeCalls).toBe(0);
    expect(called).toBe(false);
  });

  it("refuses an engine that predates discovery", async () => {
    const network = new FakeNetwork(async () => {
      throw serverError(400, "bad request");
    });
    const worker = Worker.createLocal(network, "gated", "pid", {
      requiredCapabilities: [ENGINE_INFO_CAPABILITY],
    });

    const error = await worker.start().catch((caught: unknown) => caught);

    expect(error).toBeInstanceOf(EngineIncompatibleError);
    expect((error as EngineIncompatibleError).status).toBe(400);
    expect((error as EngineIncompatibleError).missingCapabilities).toEqual([ENGINE_INFO_CAPABILITY]);
    expect(network.sendCalls).toBe(1);
    expect(network.subscribeCalls).toBe(0);
  });

  it("can recover after a transient admission failure", async () => {
    let attempts = 0;
    const network = new FakeNetwork(async () => {
      attempts++;
      if (attempts === 1) throw serverError(429, "rate limited");
      return response(engineInfo());
    });
    const worker = Worker.createLocal(network, "gated", "pid", {
      requiredCapabilities: [ENGINE_INFO_CAPABILITY],
      discoveryRetry: new Constant({ maxAttempts: 2, delayMs: 0 }),
    });
    worker.register("user", () => undefined);

    await worker.start();

    expect(attempts).toBe(2);
    expect(network.subscribeCalls).toBe(1);
    await worker.stop();
  });

  it("keeps access denial as the original transport error", async () => {
    const denied = serverError(403, "access denied");
    const network = new FakeNetwork(async () => {
      throw denied;
    });
    const worker = Worker.createLocal(network, "gated", "pid", {
      requiredCapabilities: [ENGINE_INFO_CAPABILITY],
      discoveryRetry: new Constant({ maxAttempts: 3, delayMs: 0 }),
    });

    const error = await worker.start().catch((caught: unknown) => caught);

    expect(error).toBe(denied);
    expect(network.sendCalls).toBe(1);
    expect(network.subscribeCalls).toBe(0);
  });

  it("lets an optional-only worker proceed when discovery is absent", async () => {
    const network = new FakeNetwork(async () => {
      throw serverError(400, "bad request");
    });
    const worker = Worker.createLocal(network, "optional", "pid", {
      optionalCapabilities: [ENGINE_INFO_CAPABILITY],
      discoveryRetry: false,
    });
    worker.register("user", () => undefined);

    await worker.start();

    expect(network.subscribeCalls).toBe(1);
    expect(worker.engineInfo).toBeUndefined();
    await worker.stop();
  });
});
