import { describe, expect, it } from "vitest";
import {
  CompensationOpenError,
  InvalidCompensationPlanError,
  mapCompensationError,
} from "../src/index.js";
import {
  buildHttpBody,
  kindToEndpoint,
  reconstructResponse,
} from "../src/connectNetwork.js";
import { VERSION } from "../src/wire.js";

describe("compensation Connect transport", () => {
  it("uses the CompensationService method names", () => {
    expect(kindToEndpoint("compensation.begin")).toBe(
      "CompensationService/Begin",
    );
    expect(kindToEndpoint("compensation.action_report")).toBe(
      "CompensationService/ReportAction",
    );
    expect(kindToEndpoint("compensation.intervention_open")).toBe(
      "CompensationService/OpenIntervention",
    );
    expect(kindToEndpoint("compensation.resolve")).toBe(
      "CompensationService/Resolve",
    );
    expect(kindToEndpoint("compensation.get")).toBe(
      "CompensationService/Get",
    );
  });

  it("encodes leased writes and operator resolution bodies", () => {
    expect(
      buildHttpBody("origin", "compensation.begin", {
        id: "run-1",
        pid: "worker-a",
        version: 1,
        recordVersion: 1,
        originalFailure: { value: { data: "YmlsbGluZw==" } },
        actions: [{ actionId: "release", targetChildId: "run-1.0" }],
      }),
    ).toEqual({
      origin: "origin",
      id: "run-1",
      pid: "worker-a",
      version: 1,
      recordVersion: 1,
      originalFailure: { value: { data: "YmlsbGluZw==" } },
      actions: [{ actionId: "release", targetChildId: "run-1.0" }],
    });

    expect(
      buildHttpBody("origin", "compensation.resolve", {
        id: "run-1",
        actionId: "release",
        resolution: "mark_completed",
        actionOutcome: "completed",
      }),
    ).toEqual({
      origin: "origin",
      id: "run-1",
      actionId: "release",
      resolution: "mark_completed",
      actionOutcome: "completed",
    });
  });

  it("normalizes proto3 int64 timestamps and intervention history", () => {
    const response = reconstructResponse(
      "compensation.begin",
      "corr",
      200,
      {
        compensation: {
          version: 1,
          id: "run-1",
          phase: "needs_intervention",
          originalFailure: { value: { data: "YmlsbGluZw==" } },
          actions: [],
          intervention: {
            actionId: "release",
            failure: { value: {} },
            allowedResolutions: ["mark_completed"],
            status: "open",
            openedAt: "1700000000001",
            intentDigest: "digest",
          },
          interventions: [
            {
              actionId: "release",
              failure: { value: {} },
              allowedResolutions: ["mark_completed"],
              status: "open",
              openedAt: "1700000000001",
              intentDigest: "digest",
            },
          ],
          intentDigest: "record",
          createdAt: "1700000000000",
          updatedAt: "1700000000001",
          rootState: "pending",
        },
        promise: {
          id: "run-1",
          state: "pending",
          param: {},
          value: {},
          tags: {},
          timeoutAt: 1,
          createdAt: 1,
        },
        created: true,
      },
    );
    const data = response.data as {
      compensation: {
        createdAt: number;
        interventions: Array<{ openedAt: number }>;
      };
      created: boolean;
    };
    expect(data.created).toBe(true);
    expect(data.compensation.createdAt).toBe(1_700_000_000_000);
    expect(data.compensation.interventions[0]?.openedAt).toBe(
      1_700_000_000_001,
    );
  });

  it("maps NATS and Connect refusal shapes to typed errors", () => {
    const record = {
      version: 1,
      id: "run-1",
      phase: "declared",
      originalFailure: { value: {} },
      actions: [],
      interventions: [],
      intentDigest: "digest",
      createdAt: 1,
      updatedAt: 1,
      rootState: "pending",
    };
    const nats = Object.assign(new Error("server error: status 409"), {
      response: {
        kind: "task.fulfill",
        head: { corrId: "c", status: 409, version: VERSION },
        data: { code: "compensation_open", compensation: record },
      },
    });
    const open = mapCompensationError(nats, "task.fulfill");
    expect(open).toBeInstanceOf(CompensationOpenError);
    expect(open?.record?.id).toBe("run-1");

    const connect = Object.assign(new Error("server error: status 400"), {
      response: {
        kind: "compensation.begin",
        head: { corrId: "c", status: 400, version: VERSION },
        data: "compensation.begin failed: invalid_compensation_plan: duplicate action",
      },
    });
    expect(
      mapCompensationError(connect, "compensation.begin"),
    ).toBeInstanceOf(InvalidCompensationPlanError);
  });
});
