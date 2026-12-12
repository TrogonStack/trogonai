import { describe, expect, it } from "vitest";
import { Client } from "../src/client.js";
import { defaultCodec } from "../src/codec.js";
import {
  PAYLOAD_TOO_LARGE_CODE,
  PayloadTooLargeError,
  payloadTooLargeFromValue,
  statusOf,
} from "../src/errors.js";
import { NatsNetwork } from "../src/network.js";
import { Worker } from "../src/worker.js";
import { withLiveEngine } from "./helpers/liveHarness.ts";

const E2E = process.env["DURABLE_NATS_E2E"] === "1";
const SMALL_MAX_PAYLOAD = 32_768;
const SMALL_STATE_LIMIT = SMALL_MAX_PAYLOAD - 256;
const SMALL_BROKER_CONFIG = `jetstream: true
max_payload: ${SMALL_MAX_PAYLOAD}
`;

function createData(id: string, rawBytes: number): {
  id: string;
  timeoutAt: number;
  param: ReturnType<typeof defaultCodec.encode>;
  tags: Record<string, string>;
} {
  return {
    id,
    timeoutAt: Date.now() + 60_000,
    param: defaultCodec.encode(["x".repeat(rawBytes)]),
    tags: {},
  };
}

async function sendCreate(
  network: NatsNetwork,
  id: string,
  rawBytes: number,
): Promise<unknown> {
  return network
    .send({
      kind: "promise.create",
      head: { corrId: "", version: "" },
      data: createData(id, rawBytes),
    })
    .catch((error: unknown) => error);
}

describe.skipIf(!E2E)("payload limits against a real engine", () => {
  it(
    "refuses an oversized NATS start immediately and leaves no state",
    async (context) => {
      await withLiveEngine(
        context,
        async (engine) => {
          const origin = `payload-nats-${Date.now()}`;
          const network = await NatsNetwork.connect({ url: engine.natsUrl }, origin);
          try {
            const id = `nats-transport-${Date.now()}`;
            const started = performance.now();
            const error = await sendCreate(network, id, 100_000);
            const elapsedMs = performance.now() - started;

            expect(error).toBeInstanceOf(PayloadTooLargeError);
            expect(error).toMatchObject({
              code: PAYLOAD_TOO_LARGE_CODE,
              operation: "promise.create",
              limit: SMALL_MAX_PAYLOAD,
              kind: "transport",
            });
            expect((error as PayloadTooLargeError).size).toBeGreaterThan(SMALL_MAX_PAYLOAD);
            expect(elapsedMs).toBeLessThan(5_000);

            const read = await network
              .send({
                kind: "promise.get",
                head: { corrId: "", version: "" },
                data: { id },
              })
              .catch((caught: unknown) => caught);
            expect(statusOf(read)).toBe(404);
          } finally {
            await network.close();
          }
        },
        { brokerConfig: SMALL_BROKER_CONFIG },
      );
    },
    120_000,
  );

  it(
    "maps a value that fits NATS transport but exceeds the state budget",
    async (context) => {
      await withLiveEngine(
        context,
        async (engine) => {
          const origin = `payload-state-${Date.now()}`;
          const network = await NatsNetwork.connect({ url: engine.natsUrl }, origin);
          try {
            const error = await sendCreate(network, `nats-state-${Date.now()}`, 24_000);

            expect(error).toBeInstanceOf(PayloadTooLargeError);
            expect(error).toMatchObject({
              code: PAYLOAD_TOO_LARGE_CODE,
              operation: "promise.create",
              limit: SMALL_STATE_LIMIT,
              kind: "state",
            });
            expect((error as PayloadTooLargeError).size).toBeGreaterThan(SMALL_STATE_LIMIT);
          } finally {
            await network.close();
          }
        },
        { brokerConfig: SMALL_BROKER_CONFIG },
      );
    },
    120_000,
  );

  it(
    "checks the Connect body before sending and maps the engine 429 body refusal",
    async (context) => {
      await withLiveEngine(
        context,
        async (engine) => {
          const group = `payload-http-${Date.now()}`;
          const client = await Client.connect({
            natsUrl: engine.natsUrl,
            httpUrl: engine.httpUrl,
            group,
            origin: group,
          });
          const permissive = await Client.connect({
            natsUrl: engine.natsUrl,
            httpUrl: engine.httpUrl,
            group,
            origin: group,
            httpBodyLimitBytes: 8_000_000,
          });
          try {
            const localId = `http-preflight-${Date.now()}`;
            const local = await client.promises
              .create(localId, {
                timeoutAt: Date.now() + 60_000,
                param: ["x".repeat(4_000_000)],
              })
              .catch((caught: unknown) => caught);

            expect(local).toBeInstanceOf(PayloadTooLargeError);
            expect(local).toMatchObject({
              code: PAYLOAD_TOO_LARGE_CODE,
              operation: "promise.create",
              limit: 4_194_304,
              kind: "transport",
            });
            expect((local as PayloadTooLargeError).size).toBeGreaterThan(4_194_304);
            const localRead = await client.promises
              .get(localId)
              .catch((caught: unknown) => caught);
            expect(statusOf(localRead)).toBe(404);

            const serverId = `http-server-${Date.now()}`;
            const server = await permissive.promises
              .create(serverId, {
                timeoutAt: Date.now() + 60_000,
                param: ["x".repeat(3_145_700)],
              })
              .catch((caught: unknown) => caught);

            expect(server).toBeInstanceOf(PayloadTooLargeError);
            expect(server).toMatchObject({
              code: PAYLOAD_TOO_LARGE_CODE,
              operation: "promise.create",
              limit: 4_194_304,
              kind: "transport",
            });
            expect((server as PayloadTooLargeError).size).toBeGreaterThan(4_194_304);
            const serverRead = await permissive.promises
              .get(serverId)
              .catch((caught: unknown) => caught);
            expect(statusOf(serverRead)).toBe(404);
          } finally {
            await permissive.close();
            await client.close();
          }
        },
        { brokerConfig: SMALL_BROKER_CONFIG },
      );
    },
    120_000,
  );

  it(
    "maps a Connect state refusal",
    async (context) => {
      await withLiveEngine(
        context,
        async (engine) => {
          const group = `payload-http-state-${Date.now()}`;
          const client = await Client.connect({
            natsUrl: engine.natsUrl,
            httpUrl: engine.httpUrl,
            group,
            origin: group,
          });
          try {
            const error = await client.promises
              .create(`http-state-${Date.now()}`, {
                timeoutAt: Date.now() + 60_000,
                param: ["x".repeat(24_000)],
              })
              .catch((caught: unknown) => caught);

            expect(error).toBeInstanceOf(PayloadTooLargeError);
            expect(error).toMatchObject({
              code: PAYLOAD_TOO_LARGE_CODE,
              operation: "promise.create",
              limit: SMALL_STATE_LIMIT,
              kind: "state",
            });
          } finally {
            await client.close();
          }
        },
        { brokerConfig: SMALL_BROKER_CONFIG },
      );
    },
    120_000,
  );

  it(
    "ends a worker run rejected when its result exceeds the transport limit",
    async (context) => {
      await withLiveEngine(
        context,
        async (engine) => {
          const group = `payload-worker-${Date.now()}`;
          const client = await Client.connect({
            natsUrl: engine.natsUrl,
            httpUrl: engine.httpUrl,
            group,
            origin: group,
          });
          const worker = await Worker.connect({
            url: engine.natsUrl,
            group,
            pid: `${group}-pid`,
            ttl: 30_000,
            origin: group,
          });
          let calls = 0;
          worker.register("huge", async () => {
            calls++;
            return "x".repeat(100_000);
          });
          try {
            await worker.start();
            const handle = await client.workflows.start(
              `worker-transport-${Date.now()}`,
              "huge",
              [],
            );
            const error = await handle
              .result({ timeoutMs: 15_000 })
              .catch((caught: unknown) => caught);

            expect(error).toBeInstanceOf(PayloadTooLargeError);
            expect(error).toMatchObject({
              code: PAYLOAD_TOO_LARGE_CODE,
              operation: "task.fulfill",
              limit: SMALL_MAX_PAYLOAD,
              kind: "transport",
            });
            expect((error as PayloadTooLargeError).size).toBeGreaterThan(SMALL_MAX_PAYLOAD);
            expect(calls).toBe(1);

            const root = await client.promises.get(handle.id);
            expect(root.state).toBe("rejected");
            expect(payloadTooLargeFromValue(root.value)).toBeInstanceOf(PayloadTooLargeError);
            expect(JSON.stringify(root.value)).not.toContain("x".repeat(100));
          } finally {
            await worker.stop();
            await client.close();
          }
        },
        { brokerConfig: SMALL_BROKER_CONFIG },
      );
    },
    120_000,
  );

  it(
    "ends a worker run rejected when its result exceeds the state budget",
    async (context) => {
      await withLiveEngine(
        context,
        async (engine) => {
          const group = `payload-worker-state-${Date.now()}`;
          const client = await Client.connect({
            natsUrl: engine.natsUrl,
            httpUrl: engine.httpUrl,
            group,
            origin: group,
          });
          const worker = await Worker.connect({
            url: engine.natsUrl,
            group,
            pid: `${group}-pid`,
            ttl: 30_000,
            origin: group,
          });
          let calls = 0;
          worker.register("large", async () => {
            calls++;
            return "x".repeat(24_000);
          });
          try {
            await worker.start();
            const handle = await client.workflows.start(
              `worker-state-${Date.now()}`,
              "large",
              [],
            );
            const error = await handle
              .result({ timeoutMs: 15_000 })
              .catch((caught: unknown) => caught);

            expect(error).toBeInstanceOf(PayloadTooLargeError);
            expect(error).toMatchObject({
              code: PAYLOAD_TOO_LARGE_CODE,
              operation: "task.fulfill",
              limit: SMALL_STATE_LIMIT,
              kind: "state",
            });
            expect(calls).toBe(1);
          } finally {
            await worker.stop();
            await client.close();
          }
        },
        { brokerConfig: SMALL_BROKER_CONFIG },
      );
    },
    120_000,
  );
});
