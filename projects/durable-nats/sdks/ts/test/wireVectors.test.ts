import { describe, expect, it } from "vitest";
import { readFileSync } from "fs";
import { dirname, join } from "path";
import { fileURLToPath } from "url";

import { JsonBase64Codec } from "../src/codec.js";
import { buildHttpBody, reconstructResponse } from "../src/connectNetwork.js";
import { decodeReply } from "../src/network.js";
import { digestArgs } from "../src/errors.js";
import {
  decodeTaskRecord,
  decodeTaskRetryDecision,
  type DurablePromise,
  type RequestEnvelope,
  type ResponseEnvelope,
  type Schedule,
  type Task,
  type Value,
} from "../src/wire.js";

const __dirname = dirname(fileURLToPath(import.meta.url));
const CONFORMANCE_DIR = join(__dirname, "../../../conformance");

function load(name: string): any {
  return JSON.parse(readFileSync(join(CONFORMANCE_DIR, name), "utf8"));
}

const wireVectors = load("wire_vectors.json");
const transportVectors = load("transport_vectors.json");
const legacyFixture = load("legacy/wire_scenario_legacy.json");

const codec = new JsonBase64Codec();

const encoder = new TextEncoder();

describe("wire vectors: Value reader", () => {
  for (const testCase of wireVectors.valueVectors) {
    it(testCase.id, () => {
      const expected = testCase.tsSdk;
      expect(expected.action).toBe("accept");
      const payload = JSON.stringify({ head: { status: 200 }, data: testCase.json });
      expect(decodeReply(encoder.encode(payload)).data).toEqual(expected.value);
    });
  }
});

describe("wire vectors: codec reader", () => {
  for (const testCase of wireVectors.codecVectors) {
    it(testCase.id, () => {
      const expected = testCase.tsSdk;
      const decode = () => codec.decode(testCase.value as Value);
      if (expected.decode === "error") {
        expect(decode).toThrow();
      } else if (expected.decode === "empty") {
        expect(decode()).toBeUndefined();
      } else {
        expect(expected.decode).toBe("value");
        expect(decode()).toEqual(expected.decoded);
      }
    });
  }

  it("encodes with base64url without padding", () => {
    expect(codec.encode({ a: 1 })).toEqual({ data: "eyJhIjoxfQ" });
    expect(codec.encode(null)).toEqual({ data: "bnVsbA" });
  });
});

describe("wire vectors: response reader", () => {
  for (const testCase of wireVectors.responseVectors) {
    it(testCase.id, () => {
      const expected = testCase.readers.tsSdk;

      if (testCase.id === "structured-connect-error") {
        const actual = reconstructResponse(
          "promise.register_callback",
          "c-connect",
          testCase.httpStatus,
          testCase.httpBody,
        );
        expect(actual.head.status).toBe(expected.status);
        expect(actual.head.version).toBe(expected.version);
        expect(actual.data).toEqual(expected.data);
        return;
      }

      if (testCase.id === "malformed-json") {
        expect(() => decodeReply(encoder.encode(testCase.rawText))).toThrow();
        expect(expected.envelope).toBe("reject");
        return;
      }

      const raw = testCase.rawJson ?? JSON.stringify(testCase.envelope);
      let envelope: ResponseEnvelope<any>;
      try {
        envelope = decodeReply(encoder.encode(raw));
      } catch {
        expect(expected.envelope).toBe("reject");
        return;
      }
      expect(expected.envelope).toBe("accept");

      if (expected.status !== undefined) {
        expect(envelope.head.status).toBe(expected.status);
      }
      if (expected.version !== undefined) {
        expect(envelope.head.version).toBe(expected.version);
      }
      if (expected.data !== undefined) {
        expect(envelope.data).toEqual(expected.data);
      }
      if (expected.revision !== undefined) {
        expect((envelope.data as any).inventoryRevision).toBe(expected.revision);
      }

      if (testCase.id === "unknown-fields") {
        expect("futureTop" in (envelope as any)).toBe(expected.topLevelPreserved);
        expect("futureData" in (envelope.data as any)).toBe(expected.dataUnknownPreserved);
        const promise = (envelope.data as any).promise as DurablePromise & Record<string, unknown>;
        expect("futurePromise" in promise).toBe(expected.promiseUnknownPreserved);
        expect("futureParam" in (promise.param as Record<string, unknown>)).toBe(
          expected.promiseUnknownPreserved,
        );
      }

      if (testCase.id === "null-param-in-promise") {
        const promise = (envelope.data as any).promise as DurablePromise;
        expect(promise.param).toBeNull();
      }
    });
  }
});

describe("wire vectors: argument digests", () => {
  for (const testCase of wireVectors.digestVectors) {
    it(testCase.id, () => {
      expect(testCase.portable).toBe(false);
      expect(digestArgs(testCase.args)).toBe(testCase.digests.tsSdk);
    });
  }
});

describe("wire vectors: transport request bodies", () => {
  for (const testCase of transportVectors.cases) {
    it(testCase.id, () => {
      const body = buildHttpBody(
        transportVectors.origin,
        testCase.kind,
        testCase.data,
      );
      const actualWire = JSON.parse(JSON.stringify(body));
      const expectedWire = JSON.parse(JSON.stringify(testCase.httpBody));
      // buildHttpBody leaves absent source fields undefined, so JSON.stringify
      // omits them. The other SDKs emit null. Proto3 treats both as unset.
      for (const key of Object.keys(expectedWire)) {
        if (expectedWire[key] === null && !(key in actualWire)) {
          delete expectedWire[key];
        }
      }
      expect(actualWire).toEqual(expectedWire);
    });
  }
});

describe("wire vectors: version transport request bodies", () => {
  for (const testCase of transportVectors.versionTransportVectors) {
    it(testCase.id, () => {
      const body = buildHttpBody(
        transportVectors.origin,
        testCase.kind,
        testCase.natsData,
      );
      const actualWire = JSON.parse(JSON.stringify(body));
      const expectedWire = JSON.parse(JSON.stringify(testCase.httpBody));
      expect(actualWire).toEqual(expectedWire);
    });
  }
});

describe("wire vectors: legacy fixture", () => {
  it("reads every legacy request and response", () => {
    for (const step of legacyFixture.steps) {
      const request = JSON.parse(JSON.stringify(step.request)) as RequestEnvelope;
      const response = decodeReply<any>(encoder.encode(JSON.stringify(step.response)));
      expect(request.head.version).toBe(legacyFixture.version);
      expect(response.head.version).toBe(legacyFixture.version);
      expect(response.kind).toBe(step.response.kind);
      expect(response.head.status).toBeGreaterThanOrEqual(200);

      if (response.data.promise) {
        const promise = response.data.promise as DurablePromise;
        expect(typeof promise.id).toBe("string");
        expect(typeof promise.timeoutAt).toBe("number");
        expect(typeof promise.createdAt).toBe("number");
      }
      if (response.data.task) {
        const task = response.data.task as Task;
        expect(typeof task.id).toBe("string");
        expect(Array.isArray(task.resumes)).toBe(true);
      }
      if (response.data.schedule) {
        const schedule = response.data.schedule as Schedule;
        expect(typeof schedule.id).toBe("string");
        expect(typeof schedule.cron).toBe("string");
      }
      if (response.data.preload) {
        expect(Array.isArray(response.data.preload)).toBe(true);
      }

      if (step.step === 6) expect(response.head.status).toBe(200);
      if (step.step === 22) expect(response.head.status).toBe(422);
    }
  });
});

describe("wire vectors: task retry envelope records", () => {
  const taskRecords = wireVectors.recordVectors.filter(
    (testCase: any) => testCase.record === "task",
  );
  for (const testCase of taskRecords) {
    it(testCase.id, () => {
      const expected = testCase.engine;
      if (expected.action === "reject") {
        expect(() => decodeTaskRecord(testCase.json)).toThrow();
        return;
      }
      const task = decodeTaskRecord(testCase.json);
      if (expected.value === null) {
        expect(expected.field in task).toBe(false);
      } else {
        expect((task as unknown as Record<string, unknown>)[expected.field]).toEqual(
          expected.value,
        );
      }
    });
  }
});

describe("wire vectors: retry decisions", () => {
  for (const testCase of wireVectors.retryDecisionVectors) {
    it(testCase.id, () => {
      const expected = testCase.engine.action;
      const decode = () => decodeTaskRetryDecision(testCase.json.retry);
      const encode = () => buildHttpBody("origin", "task.release", testCase.json);
      if (expected === "reject") {
        expect(decode).toThrow();
        expect(encode).toThrow();
        return;
      }
      const decision = decode();
      if (testCase.json.retry === undefined) {
        expect(decision).toBeUndefined();
        expect("retry" in (encode() as Record<string, unknown>)).toBe(false);
      } else {
        expect(decision).toEqual(testCase.json.retry);
        expect((encode() as { retry: unknown }).retry).toEqual(testCase.json.retry);
      }
    });
  }
});

describe("wire vectors: transport task parking", () => {
  it("reads proto3 JSON parking counters over Connect", () => {
    const response = reconstructResponse("task.get", "corr", 200, {
      task: {
        id: "vec-parked-task",
        state: "pending",
        version: 0,
        resumes: [],
        parked: {
          reason: "version_unavailable",
          function: "work",
          version: "v2",
          subject: "nats://workers.main.v2",
          dispatchCount: "3",
          lastDispatchAt: "1700000000000",
        },
      },
    });
    const task = (response.data as { task: Task }).task;
    expect(task.parked).toEqual({
      reason: "version_unavailable",
      function: "work",
      version: "v2",
      subject: "nats://workers.main.v2",
      dispatchCount: 3,
      lastDispatchAt: 1700000000000,
    });
  });
});

describe("wire vectors: transport retry envelope", () => {
  const taskRecords = transportVectors.recordVectors.filter(
    (testCase: any) => testCase.record === "task",
  );
  for (const testCase of taskRecords) {
    it(`${testCase.id} over NATS`, () => {
      const task = decodeTaskRecord(testCase.nats);
      expect(task.attempt).toBe(testCase.nats.attempt);
      expect(task.attemptCount).toBe(testCase.nats.attemptCount);
      expect(task.policyId).toBe(testCase.nats.policyId);
      expect(task.failureClass).toBe(testCase.nats.failureClass);
      expect(task.nextRetryAt).toBe(testCase.nats.nextRetryAt);
    });

    it(`${testCase.id} over Connect`, () => {
      const response = reconstructResponse("task.acquire", "corr", 200, {
        task: testCase.http,
        promise: {
          id: "promise-1",
          state: "pending",
          param: {},
          value: {},
          tags: {},
          timeoutAt: 1,
          createdAt: 1,
        },
        preload: [],
      });
      const task = (response.data as { task: Task }).task;
      expect(task.attempt).toBe(testCase.http.attempt);
      expect(task.attemptCount).toBe(testCase.http.attemptCount);
      expect(task.policyId).toBe(testCase.http.policyId);
      expect(task.failureClass).toBe(testCase.http.failureClass);
      expect(task.nextRetryAt).toBe(testCase.http.nextRetryAt);
    });
  }
});
