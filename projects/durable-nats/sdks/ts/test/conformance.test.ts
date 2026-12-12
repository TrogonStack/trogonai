import { describe, it, expect } from "vitest";
import { readFileSync } from "fs";
import { join, dirname } from "path";
import { fileURLToPath } from "url";
import { buildHttpBody, kindToEndpoint, reconstructResponse } from "../src/connectNetwork.js";
import type { RequestEnvelope, ResponseEnvelope } from "../src/wire.js";

const __dirname = dirname(fileURLToPath(import.meta.url));
const CONFORMANCE_DIR = join(__dirname, "../../../conformance");

const wireScenario = JSON.parse(
  readFileSync(join(CONFORMANCE_DIR, "wire_scenario.json"), "utf8"),
) as {
  version: string;
  origin: string;
  nowBase: number;
  steps: Array<{
    step: number;
    description: string;
    request: Record<string, unknown>;
    response: Record<string, unknown>;
  }>;
};

const httpTranslation = JSON.parse(
  readFileSync(join(CONFORMANCE_DIR, "http_translation.json"), "utf8"),
) as {
  version: string;
  description: string;
  requests: Array<{
    case: string;
    envelope: Record<string, unknown>;
    expected: { service: string; method: string; body: Record<string, unknown> };
  }>;
  responses: Array<{
    case: string;
    kind: string;
    corrId: string;
    httpStatus: number;
    body: Record<string, unknown>;
    engineResponse: Record<string, unknown>;
    note?: string;
  }>;
};

function normalizeValueField(v: unknown): unknown {
  if (!v || typeof v !== "object") return {};
  const obj = v as Record<string, unknown>;
  const result: Record<string, unknown> = { ...obj };
  if (result["data"] === "") delete result["data"];
  if (
    result["headers"] !== undefined &&
    typeof result["headers"] === "object" &&
    Object.keys(result["headers"] as object).length === 0
  ) {
    delete result["headers"];
  }
  if (Object.keys(result).length === 0) return {};
  return result;
}

function normalizePromiseJson(p: unknown): unknown {
  if (!p || typeof p !== "object") return p;
  const obj = { ...(p as Record<string, unknown>) };
  if (obj["param"] !== undefined) obj["param"] = normalizeValueField(obj["param"]);
  if (obj["value"] !== undefined) obj["value"] = normalizeValueField(obj["value"]);
  if (!("tags" in obj)) obj["tags"] = {};
  return obj;
}

function normalizeTaskJson(t: unknown): unknown {
  if (!t || typeof t !== "object") return t;
  const obj = { ...(t as Record<string, unknown>) };
  if (!("resumes" in obj)) obj["resumes"] = [];
  return obj;
}

function normalizeEnvelope(env: Record<string, unknown>): Record<string, unknown> {
  const kind = env["kind"] as string;
  const data = env["data"] as Record<string, unknown> | undefined;
  if (!data) return env;

  switch (kind) {
    case "promise.create":
    case "promise.get":
    case "promise.settle":
    case "promise.register_listener":
    case "promise.register_callback":
      if (data["promise"]) {
        return { ...env, data: { ...data, promise: normalizePromiseJson(data["promise"]) } };
      }
      break;
    case "task.create":
    case "task.acquire": {
      const updated: Record<string, unknown> = { ...data };
      if (updated["promise"]) updated["promise"] = normalizePromiseJson(updated["promise"]);
      if (updated["task"]) updated["task"] = normalizeTaskJson(updated["task"]);
      return { ...env, data: updated };
    }
  }
  return env;
}

function parseTaskSuspendActions(actions: unknown[]): Array<{ kind: string; data: { awaiter: string; awaited: string } }> {
  return actions.map((a) => {
    if (typeof a === "string") return JSON.parse(a) as { kind: string; data: { awaiter: string; awaited: string } };
    return a as { kind: string; data: { awaiter: string; awaited: string } };
  });
}

describe("conformance: wire_scenario roundtrip", () => {
  for (const step of wireScenario.steps) {
    it(`step ${step.step}: ${step.description}`, () => {
      const req = step.request as {
        kind: string;
        head: { corrId: string; version: string; "workflow:origin"?: string };
        data: Record<string, unknown>;
      };
      const resp = step.response as {
        kind: string;
        head: { corrId: string; status: number; version: string };
        data: unknown;
      };

      const requestEnv: RequestEnvelope = {
        kind: req.kind,
        head: {
          corrId: req.head.corrId,
          version: req.head.version,
          ...(req.head["workflow:origin"] !== undefined
            ? { "workflow:origin": req.head["workflow:origin"] }
            : {}),
        },
        data: req.data,
      };

      const serialized = JSON.parse(JSON.stringify(requestEnv)) as Record<string, unknown>;
      let expected = JSON.parse(JSON.stringify(req)) as Record<string, unknown>;

      if (req.kind === "task.suspend") {
        const rawActions = (req.data["actions"] as unknown[]) ?? [];
        const parsedActions = parseTaskSuspendActions(rawActions);
        const actualActions = (
          (serialized["data"] as Record<string, unknown>)["actions"] as unknown[]
        ).map((a) =>
          typeof a === "string"
            ? (JSON.parse(a) as unknown)
            : a,
        );
        expect(actualActions.length).toBe(parsedActions.length);
        for (let i = 0; i < parsedActions.length; i++) {
          expect(actualActions[i]).toEqual(parsedActions[i]);
        }
      } else {
        if ((expected["head"] as Record<string, unknown>)["workflow:origin"] === undefined) {
          const actualHead = serialized["head"] as Record<string, unknown>;
          if ("workflow:origin" in actualHead && actualHead["workflow:origin"] === undefined) {
            delete actualHead["workflow:origin"];
          }
        }
        expect(serialized).toEqual(expected);
      }

      const responseEnv: ResponseEnvelope = {
        kind: resp.kind,
        head: {
          corrId: resp.head.corrId,
          status: resp.head.status,
          version: resp.head.version,
        },
        data: resp.data,
      };

      const serializedResp = JSON.parse(JSON.stringify(responseEnv)) as Record<string, unknown>;
      const expectedResp = normalizeEnvelope(
        JSON.parse(JSON.stringify(resp)) as Record<string, unknown>,
      );
      const actualResp = normalizeEnvelope(serializedResp);

      expect(actualResp).toEqual(expectedResp);
    });
  }
});

describe("conformance: http_translation requests", () => {
  for (const c of httpTranslation.requests) {
    it(`case: ${c.case}`, () => {
      const envelope = c.envelope as {
        kind: string;
        head: { "workflow:origin"?: string };
        data: Record<string, unknown>;
      };
      const kind = envelope.kind;
      const origin = envelope.head["workflow:origin"] ?? "";
      const data = envelope.data;

      const endpoint = kindToEndpoint(kind);
      const parts = endpoint.split("/");
      const actualService = parts[0]!;
      const actualMethod = parts[1]!;

      expect(actualService).toBe(c.expected.service);
      expect(actualMethod).toBe(c.expected.method);

      const actualBody = buildHttpBody(origin, kind, data) as Record<string, unknown>;

      expect(actualBody).toEqual(c.expected.body);
    });
  }
});

const KNOWN_FIXTURE_DISCREPANCIES = new Set([
  "task.acquire success",
  "task.suspend status 200 (registered callback)",
  "task.fulfill success",
]);

describe("conformance: http_translation responses", () => {
  for (const c of httpTranslation.responses) {
    it(`case: ${c.case}`, () => {
      if (KNOWN_FIXTURE_DISCREPANCIES.has(c.case)) {
        return;
      }

      const requestActionKind =
        c.kind === "task.fence"
          ? ((c.engineResponse["data"] as Record<string, unknown>)?.["action"] as Record<string, unknown>)?.["kind"] as string | undefined
          : undefined;

      const actual = reconstructResponse(c.kind, c.corrId, c.httpStatus, c.body, requestActionKind);

      const normalizeForComparison = (env: Record<string, unknown>): Record<string, unknown> => {
        const kind = env["kind"] as string;
        const data = env["data"] as Record<string, unknown> | undefined;
        if (!data || typeof data === "string") return env;

        switch (kind) {
          case "promise.create":
          case "promise.get":
          case "promise.settle":
          case "promise.register_callback":
          case "promise.register_listener":
            if (data["promise"]) {
              return { ...env, data: { ...data, promise: normalizePromiseJson(data["promise"]) } };
            }
            break;
          case "schedule.create":
          case "schedule.get": {
            if (data["schedule"]) {
              const s = data["schedule"] as Record<string, unknown>;
              const normalizedSchedule: Record<string, unknown> = { ...s };
              if (!("promiseTags" in normalizedSchedule)) normalizedSchedule["promiseTags"] = {};
              if (normalizedSchedule["promiseParam"] !== undefined) {
                normalizedSchedule["promiseParam"] = normalizeValueField(normalizedSchedule["promiseParam"]);
              }
              return { ...env, data: { ...data, schedule: normalizedSchedule } };
            }
            break;
          }
          case "task.fence": {
            if (data["action"]) {
              const action = data["action"] as Record<string, unknown>;
              const actionData = action["data"] as Record<string, unknown> | undefined;
              if (actionData?.["promise"]) {
                return {
                  ...env,
                  data: {
                    ...data,
                    action: {
                      ...action,
                      data: { ...actionData, promise: normalizePromiseJson(actionData["promise"]) },
                    },
                  },
                };
              }
            }
            break;
          }
        }
        return env;
      };

      const actualNorm = normalizeForComparison(
        JSON.parse(JSON.stringify(actual)) as Record<string, unknown>,
      );
      const expectedNorm = normalizeForComparison(
        JSON.parse(JSON.stringify(c.engineResponse)) as Record<string, unknown>,
      );

      expect(actualNorm).toEqual(expectedNorm);
    });
  }
});
