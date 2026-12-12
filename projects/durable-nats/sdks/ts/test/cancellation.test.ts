import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import {
  AckConflictError,
  CancelIdConflictError,
  CancellationNamespace,
  CancellationNotFoundError,
  CancellationNotAcquiredError,
  Client,
  LeaseHolderMismatchError,
  LocalUnsupportedOperationError,
  NetworkError,
  ParentCanceledError,
  ReconcileConflictError,
  UnsupportedReasonVersionError,
  UnrecognizedReplyError,
  mapCancellationError,
  type CancelRunOptions,
  type DurablePromise,
  type Network,
  type RequestEnvelope,
  type ResponseEnvelope,
} from "../src/index.js";
import { VERSION } from "../src/wire.js";
import { buildHttpBody } from "../src/connectNetwork.js";
import { sendCancellationAck } from "../src/cancellation.js";
import { assertSuccessReplyData } from "../src/reply.js";

const __dirname = dirname(fileURLToPath(import.meta.url));
const vectors = JSON.parse(
  readFileSync(
    join(__dirname, "../../../conformance/wire_vectors.json"),
    "utf8",
  ),
);

const promise: DurablePromise = {
  id: "run",
  state: "rejected_canceled",
  param: {},
  value: {},
  tags: {},
  timeoutAt: 1,
  createdAt: 1,
};

const record = {
  id: "run",
  cancelId: "c-1",
  rootId: "run",
  rootCancelId: "c-1",
  stage: "accepted",
  winner: "canceled",
  reason: {
    version: 1,
    code: "user",
    detail: "stop",
    requesterAuthenticated: false,
    requestedAt: 1,
  },
  effect: { certainty: "none" },
  children: [],
  detached: [],
  childrenTruncated: false,
  detachedTruncated: false,
  acceptedAt: 1,
  rootState: "rejected_canceled",
  intentDigest: "digest",
};

function ok<D, R>(env: RequestEnvelope<D>, data: R): ResponseEnvelope<R> {
  return {
    kind: env.kind,
    head: { corrId: "", status: 200, version: VERSION },
    data,
  };
}

class FakeNetwork implements Network {
  readonly requests: RequestEnvelope<unknown>[] = [];
  private readonly handler: (
    env: RequestEnvelope<unknown>,
    attempt: number,
  ) => Promise<ResponseEnvelope<unknown>>;

  constructor(
    handler: (
      env: RequestEnvelope<unknown>,
      attempt: number,
    ) => Promise<ResponseEnvelope<unknown>>,
  ) {
    this.handler = handler;
  }

  async send<D, R>(env: RequestEnvelope<D>): Promise<ResponseEnvelope<R>> {
    this.requests.push(
      JSON.parse(JSON.stringify(env)) as RequestEnvelope<unknown>,
    );
    return (await this.handler(
      env as RequestEnvelope<unknown>,
      this.requests.length - 1,
    )) as ResponseEnvelope<R>;
  }

  subscribe(): Promise<() => void> {
    return Promise.resolve(() => undefined);
  }

  publish(): Promise<void> {
    return Promise.resolve();
  }

  close(): Promise<void> {
    return Promise.resolve();
  }
}

function success(env: RequestEnvelope<unknown>): ResponseEnvelope<unknown> {
  if (env.kind === "cancel.request") {
    return ok(env, { cancellation: record, promise, created: true });
  }
  return ok(env, { cancellation: record, promise });
}

function natsError(
  status: number,
  code: string,
  extra: Record<string, unknown> = {},
): Error {
  return Object.assign(new Error(`server error: status ${status}`), {
    response: {
      kind: "cancel.request",
      head: { corrId: "", status, version: VERSION },
      data: { code, message: "refused", ...extra },
    },
  });
}

function connectError(status: number, code: string): Error {
  return Object.assign(new Error(`server error: status ${status}`), {
    response: {
      kind: "cancel.request",
      head: { corrId: "", status, version: VERSION },
      data: `cancel.request failed: ${code}: refused`,
    },
  });
}

describe("cancellation wire encoding", () => {
  it("rejects a cancel reply with a missing cancellation record", () => {
    for (const kind of [
      "cancel.request",
      "cancel.get",
      "cancel.ack",
      "cancel.reconcile",
    ]) {
      const data = { promise };
      expect(() =>
        assertSuccessReplyData(kind, 200, data, "nats", data),
      ).toThrow(UnrecognizedReplyError);
    }
  });

  for (const vector of vectors.cancelVectors as Array<{
    id: string;
    steps: Array<{ kind: string; data: Record<string, unknown> }>;
  }>) {
    for (const [index, step] of vector.steps.entries()) {
      if (!step.kind.startsWith("cancel.")) continue;
      it(`${vector.id} step ${index} encodes ${step.kind}`, async () => {
        const network = new FakeNetwork(async (env) => success(env));
        const cancellations = new CancellationNamespace(network);
        const data = step.data;
        if (step.kind === "cancel.request") {
          const options: CancelRunOptions = {
            code: (data["reason"] as { code: string }).code,
            detail: (data["reason"] as { detail: string }).detail,
            cancelId: data["cancelId"] as string,
            ...(typeof data["requester"] === "string"
              ? { requester: data["requester"] }
              : {}),
          };
          await cancellations.cancel(data["id"] as string, options);
        } else if (step.kind === "cancel.get") {
          await cancellations.get(data["id"] as string);
        } else if (step.kind === "cancel.reconcile") {
          await cancellations.reconcile(data["id"] as string, {
            outcome: data["outcome"] as "no_effect",
            evidence: data["evidence"] as string,
          });
        } else if (step.kind === "cancel.ack") {
          await sendCancellationAck(network, {
            id: data["id"] as string,
            pid: data["pid"] as string,
            version: data["version"] as number,
            effect: data["effect"] as { certainty: "none" },
            cleanup: data["cleanup"] as { outcome: "completed" },
          });
        }
        const sent = network.requests[0]!;
        expect(sent.kind).toBe(step.kind);
        if (vector.id === "request-unsupported-reason-version") {
          // The SDK always writes version 1; version 2 is an engine refusal
          // fixture, not a request this API emits.
          expect(
            (sent.data as { reason: { version: number } }).reason.version,
          ).toBe(1);
          return;
        }
        expect(sent.data).toEqual(data);
        expect(buildHttpBody("origin", step.kind, sent.data)).toEqual({
          origin: "origin",
          ...data,
        });
      });
    }
  }

  it("always writes reason version 1", async () => {
    const network = new FakeNetwork(async (env) => success(env));
    await new CancellationNamespace(network).cancel("run", {
      code: "user",
      detail: "stop",
    });
    const data = network.requests[0]!.data as {
      reason: { version: number };
    };
    expect(data.reason.version).toBe(1);
  });

  it("generates one cancelId per call and reuses it across transport retries", async () => {
    const network = new FakeNetwork(async (env, attempt) => {
      if (attempt < 2) throw new NetworkError("reply lost");
      return success(env);
    });
    await new CancellationNamespace(network).cancel("run", { code: "user" });
    const ids = network.requests.map(
      (request) => (request.data as { cancelId: string }).cancelId,
    );
    expect(ids).toHaveLength(3);
    expect(new Set(ids).size).toBe(1);
  });

  it("does not retry a typed cancel refusal", async () => {
    const network = new FakeNetwork(async () => {
      throw natsError(400, "unsupported_reason_version");
    });
    await expect(
      new CancellationNamespace(network).cancel("run", { code: "user" }),
    ).rejects.toBeInstanceOf(UnsupportedReasonVersionError);
    expect(network.requests).toHaveLength(1);
  });

  it("rejects empty required cancel fields", async () => {
    const network = new FakeNetwork(async (env) => success(env));
    const cancellations = new CancellationNamespace(network);
    await expect(
      cancellations.cancel("run", { code: "", cancelId: "c" }),
    ).rejects.toThrow(RangeError);
    await expect(
      cancellations.cancel("run", { code: "user", cancelId: "" }),
    ).rejects.toThrow(RangeError);
    expect(network.requests).toHaveLength(0);
  });

  it("does not refetch a conflict that already carries the record", async () => {
    const network = new FakeNetwork(async () => {
      throw natsError(409, "cancel_id_conflict", { cancellation: record });
    });
    const error = await new CancellationNamespace(network)
      .cancel("run", { code: "user", cancelId: "c-1" })
      .catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(CancelIdConflictError);
    expect((error as CancelIdConflictError).record).toEqual(record);
    expect(network.requests).toHaveLength(1);
  });
});

describe("cancellation error mapping", () => {
  const cases = [
    ["not_found", 404, CancellationNotFoundError],
    ["unsupported_reason_version", 400, UnsupportedReasonVersionError],
    ["cancel_id_conflict", 409, CancelIdConflictError],
    ["not_acquired", 409, CancellationNotAcquiredError],
    ["lease_holder_mismatch", 409, LeaseHolderMismatchError],
    ["ack_conflict", 409, AckConflictError],
    ["reconcile_conflict", 409, ReconcileConflictError],
  ] as const;

  for (const [code, status, type] of cases) {
    it(`maps ${code} from NATS and Connect`, () => {
      const nats = mapCancellationError(
        natsError(status, code, { cancellation: record }),
        "cancel.request",
      );
      expect(nats).toBeInstanceOf(type);
      expect(nats?.code).toBe(code);
      expect(nats?.record).toEqual(record);

      const http = mapCancellationError(
        connectError(status, code),
        "cancel.request",
      );
      expect(http).toBeInstanceOf(type);
      expect(http?.code).toBe(code);
    });
  }

  it("maps parent_canceled and names the parent from data or request tags", () => {
    const fromData = mapCancellationError(
      natsError(409, "parent_canceled", { parent: "parent-1" }),
      "promise.create",
    );
    expect(fromData).toBeInstanceOf(ParentCanceledError);
    expect((fromData as ParentCanceledError).parentId).toBe("parent-1");

    const fromRequest = mapCancellationError(
      connectError(409, "parent_canceled"),
      "promise.create",
      { parentId: "parent-2" },
    );
    expect(fromRequest).toBeInstanceOf(ParentCanceledError);
    expect((fromRequest as ParentCanceledError).parentId).toBe("parent-2");
  });

  it("enriches a Connect cancel conflict with the retained record", async () => {
    const network = new FakeNetwork(async (env) => {
      if (env.kind === "cancel.request") {
        throw connectError(409, "cancel_id_conflict");
      }
      return success(env);
    });
    const cancellations = new CancellationNamespace(network);
    const error = await cancellations
      .cancel("run", { code: "user", cancelId: "c-1" })
      .catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(CancelIdConflictError);
    expect((error as CancelIdConflictError).record).toEqual(record);
  });
});

describe("local cancellation", () => {
  it("raises the typed unsupported error", async () => {
    const client = Client.local();
    await expect(client.cancellations.get("run")).rejects.toBeInstanceOf(
      LocalUnsupportedOperationError,
    );
    await expect(
      client.cancellations.cancel("run", { code: "user" }),
    ).rejects.toBeInstanceOf(LocalUnsupportedOperationError);
  });
});
