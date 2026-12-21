import { describe, expect, it } from "vitest";

import { CompensationNamespace, LocalClock, LocalNetwork } from "../src/index.js";

type Reply = { status: number; data: Record<string, any> };

async function call(
  network: LocalNetwork,
  kind: string,
  data: Record<string, unknown>,
): Promise<Reply> {
  try {
    const response = await network.send<unknown, Record<string, any>>({
      kind,
      head: { corrId: "", version: "" },
      data,
    });
    return { status: response.head.status, data: response.data };
  } catch (error) {
    const response = (error as { response?: { head: { status: number }; data: any } })
      .response;
    if (response === undefined) throw error;
    return { status: response.head.status, data: response.data };
  }
}

async function start(
  network: LocalNetwork,
  actionIds: string[],
  timeoutAt: number = Date.now() + 60_000,
): Promise<{ id: string; version: number }> {
  const id = "local-resolve";
  await call(network, "promise.create", {
    id,
    timeoutAt,
    param: {},
    tags: { "workflow:fn": "workflow", "workflow:target": "workers.test" },
  });
  const acquired = await call(network, "task.acquire", {
    id,
    version: 0,
    pid: "worker-a",
    ttl: 60_000,
  });
  const version = acquired.data["task"].version as number;
  const begun = await call(network, "compensation.begin", {
    id,
    pid: "worker-a",
    version,
    recordVersion: 1,
    originalFailure: { value: { data: "YmlsbGluZw==" } },
    actions: actionIds.map((actionId) => ({
      actionId,
      targetChildId: `${id}/${actionId}`,
    })),
  });
  expect(begun.status, JSON.stringify(begun.data)).toBe(200);
  return { id, version };
}

function report(
  network: LocalNetwork,
  run: { id: string; version: number },
  actionId: string,
  outcome: string | undefined,
  extra: Record<string, unknown> = {},
): Promise<Reply> {
  return call(network, "compensation.action_report", {
    id: run.id,
    pid: "worker-a",
    version: run.version,
    actionId,
    ...(outcome !== undefined ? { outcome } : {}),
    ...extra,
  });
}

function resolve(
  network: LocalNetwork,
  run: { id: string; version: number },
  actionId: string,
  resolution: string,
  actionOutcome?: string,
): Promise<Reply> {
  return call(network, "compensation.resolve", {
    id: run.id,
    actionId,
    resolution,
    evidence: "operator verified provider state",
    ...(actionOutcome !== undefined ? { actionOutcome } : {}),
  });
}

function openStep(
  network: LocalNetwork,
  run: { id: string; version: number },
  actionId: string,
  allowedResolutions: string[],
): Promise<Reply> {
  return call(network, "compensation.intervention_open", {
    id: run.id,
    pid: "worker-a",
    version: run.version,
    actionId,
    allowedResolutions,
    failure: { value: { data: "b3BlcmF0b3I=" } },
  });
}

const FAILURE = { failure: { value: { data: "cmVsZWFzZQ==" } } };

describe("LocalNetwork terminal compensation resolution", () => {
  it("acknowledges a failed action with any allowed label except retry", async () => {
    const network = new LocalNetwork();
    const run = await start(network, ["release"]);
    const failed = await report(network, run, "release", "failed", {
      ...FAILURE,
      allowedResolutions: ["retry", "escalated_to_finance", "mark_completed"],
    });
    expect(failed.data["compensation"].outcome).toBe("compensation_failed");

    const retry = await resolve(network, run, "release", "retry");
    expect(retry.status).toBe(409);
    expect(retry.data["code"]).toBe("compensation_closed");
    const completed = await resolve(network, run, "release", "mark_completed");
    expect(completed.status).toBe(409);
    expect(completed.data["code"]).toBe("resolution_conflict");
    const contradicted = await resolve(
      network,
      run,
      "release",
      "escalated_to_finance",
      "completed",
    );
    expect(contradicted.status).toBe(409);
    expect(contradicted.data["code"]).toBe("resolution_conflict");

    const acknowledged = await resolve(network, run, "release", "escalated_to_finance");
    expect(acknowledged.status, JSON.stringify(acknowledged.data)).toBe(200);
    const record = acknowledged.data["compensation"];
    expect(record.outcome).toBe("compensation_failed");
    expect(record.intervention.status).toBe("resolved");
    expect(record.intervention.resolution).toBe("escalated_to_finance");
    expect(record.interventions).toHaveLength(1);
    expect(record.interventions[0].status).toBe("resolved");
    expect(record.actions[0].state).toBe("failed");
    expect(record.actions[0].reports).toHaveLength(1);

    const replay = await resolve(network, run, "release", "escalated_to_finance");
    expect(replay.status).toBe(200);
    const different = await resolve(network, run, "release", "mark_completed");
    expect(different.status).toBe(409);
    expect(different.data["code"]).toBe("resolution_conflict");
    const retryAfter = await resolve(network, run, "release", "retry");
    expect(retryAfter.data["code"]).toBe("compensation_closed");

    const inspected = await call(network, "run.inspect", { id: run.id });
    expect(inspected.data["reason"].kind).toBe("terminal");
  });

  it("requires and records an outcome for an in-progress action", async () => {
    const network = new LocalNetwork();
    const run = await start(network, ["refund", "release"]);
    const opened = await openStep(network, run, "refund", [
      "mark_failed",
      "mark_completed",
      "confirmed_by_bank",
    ]);
    expect(opened.status, JSON.stringify(opened.data)).toBe(200);
    const failed = await report(network, run, "release", "failed", FAILURE);
    const terminal = failed.data["compensation"];
    expect(terminal.outcome).toBe("compensation_failed");
    expect(terminal.intervention.actionId).toBe("refund");
    expect(terminal.intervention.status).toBe("open");
    expect(terminal.actions[0].state).toBe("in_progress");

    const missing = await resolve(network, run, "refund", "confirmed_by_bank");
    expect(missing.status).toBe(409);
    expect(missing.data["code"]).toBe("compensation_closed");
    const unknown = await resolve(network, run, "refund", "confirmed_by_bank", "unknown");
    expect(unknown.status).toBe(400);
    expect(unknown.data["code"]).toBe("invalid_resolution");
    const contradicted = await resolve(network, run, "refund", "mark_failed", "completed");
    expect(contradicted.status).toBe(409);
    expect(contradicted.data["code"]).toBe("resolution_conflict");

    const resolved = await resolve(
      network,
      run,
      "refund",
      "confirmed_by_bank",
      "completed",
    );
    expect(resolved.status, JSON.stringify(resolved.data)).toBe(200);
    const record = resolved.data["compensation"];
    expect(record.outcome).toBe("compensation_failed");
    expect(record.intervention.status).toBe("resolved");
    expect(record.actions[0].state).toBe("completed");
    expect(record.actions[0].outcome).toBe("completed");
    expect(record.actions[0].reports).toHaveLength(1);
    expect(record.interventions).toHaveLength(1);
    expect(resolved.data["promise"].state).toBe("rejected");
  });

  it("acknowledges a completed action without reopening its outcome", async () => {
    const network = new LocalNetwork();
    const run = await start(network, ["refund", "release"]);
    await openStep(network, run, "refund", ["mark_failed", "mark_completed"]);
    const completed = await report(network, run, "refund", "completed");
    expect(completed.status, JSON.stringify(completed.data)).toBe(200);
    await report(network, run, "release", "failed", FAILURE);

    const markedFailed = await resolve(network, run, "refund", "mark_failed");
    expect(markedFailed.status).toBe(409);
    expect(markedFailed.data["code"]).toBe("resolution_conflict");
    const acknowledged = await resolve(network, run, "refund", "mark_completed");
    expect(acknowledged.status, JSON.stringify(acknowledged.data)).toBe(200);
    const record = acknowledged.data["compensation"];
    expect(record.outcome).toBe("compensation_failed");
    expect(record.actions[0].state).toBe("completed");
    expect(record.actions[0].reports).toHaveLength(1);
  });
});

describe("LocalNetwork resolution replay", () => {
  it("replays the resolution that completed the record", async () => {
    const network = new LocalNetwork();
    const run = await start(network, ["release"]);
    await report(network, run, "release", "unknown", {
      allowedResolutions: ["mark_failed", "mark_completed"],
    });
    const resolved = await resolve(network, run, "release", "mark_completed", "completed");
    expect(resolved.status, JSON.stringify(resolved.data)).toBe(200);
    expect(resolved.data["compensation"].outcome).toBe("completed");

    const replay = await resolve(network, run, "release", "mark_completed", "completed");
    expect(replay.status, JSON.stringify(replay.data)).toBe(200);
    expect(replay.data["compensation"]).toEqual(resolved.data["compensation"]);
    const different = await resolve(network, run, "release", "mark_failed", "failed");
    expect(different.status).toBe(409);
    expect(different.data["code"]).toBe("compensation_closed");
  });

  it("refuses resolution of a record completed by worker reports", async () => {
    const network = new LocalNetwork();
    const run = await start(network, ["release"]);
    await report(network, run, "release", "completed");
    const refused = await resolve(network, run, "release", "mark_completed", "completed");
    expect(refused.status).toBe(409);
    expect(refused.data["code"]).toBe("compensation_closed");
  });
});

describe("LocalNetwork resolution rules", () => {
  it("rejects an unknown action outcome on a live record", async () => {
    const network = new LocalNetwork();
    const run = await start(network, ["release"]);
    await report(network, run, "release", "unknown", {
      allowedResolutions: ["mark_failed", "mark_completed"],
    });
    const rejected = await resolve(network, run, "release", "mark_completed", "unknown");
    expect(rejected.status).toBe(400);
    expect(rejected.data["code"]).toBe("invalid_resolution");
    expect(rejected.data["compensation"].intervention.status).toBe("open");
  });

  it.each([[["mark_completed"]], [["retry"]]])(
    "acknowledges a failed action whose allowed list is %j with mark_failed",
    async (allowedResolutions) => {
      const network = new LocalNetwork();
      const run = await start(network, ["release"]);
      await report(network, run, "release", "failed", {
        ...FAILURE,
        allowedResolutions,
      });
      const acknowledged = await resolve(network, run, "release", "mark_failed");
      expect(acknowledged.status, JSON.stringify(acknowledged.data)).toBe(200);
      expect(acknowledged.data["compensation"].intervention.status).toBe("resolved");
      expect(acknowledged.data["compensation"].intervention.resolution).toBe(
        "mark_failed",
      );
    },
  );

  it("names the open intervention's action while the record is terminal", async () => {
    const network = new LocalNetwork();
    const run = await start(network, ["refund", "release"]);
    await report(network, run, "refund", "unknown", {
      allowedResolutions: ["mark_failed", "mark_completed"],
    });
    const failed = await report(network, run, "release", "failed", FAILURE);
    const record = failed.data["compensation"];
    expect(record.outcome).toBe("compensation_failed");
    expect(record.intervention.actionId).toBe("refund");
    expect(record.blockingActionId).toBe("refund");

    const acknowledged = await resolve(network, run, "refund", "mark_completed", "completed");
    expect(acknowledged.status, JSON.stringify(acknowledged.data)).toBe(200);
    expect(acknowledged.data["compensation"].blockingActionId).toBe("release");
  });

  it("replays an earlier resolution without resolving a later intervention", async () => {
    const network = new LocalNetwork();
    const run = await start(network, ["release"]);
    await report(network, run, "release", "unknown", {
      allowedResolutions: ["retry", "mark_failed"],
    });
    const first = await resolve(network, run, "release", "retry");
    expect(first.status, JSON.stringify(first.data)).toBe(200);
    const reopened = await report(network, run, "release", "unknown", {
      allowedResolutions: ["retry", "mark_failed"],
    });
    expect(reopened.status, JSON.stringify(reopened.data)).toBe(200);
    expect(reopened.data["compensation"].intervention.status).toBe("open");
    expect(reopened.data["compensation"].interventions).toHaveLength(2);

    const replay = await resolve(network, run, "release", "retry");
    expect(replay.status).toBe(200);
    expect(replay.data["compensation"].phase).toBe("needs_intervention");
    expect(replay.data["compensation"].intervention.status).toBe("open");

    const second = await call(network, "compensation.resolve", {
      id: run.id,
      actionId: "release",
      resolution: "retry",
      evidence: "second provider check",
    });
    expect(second.status, JSON.stringify(second.data)).toBe(200);
    expect(second.data["compensation"].intervention.status).toBe("resolved");
    expect(
      second.data["compensation"].interventions.map(
        (entry: { status: string }) => entry.status,
      ),
    ).toEqual(["resolved", "resolved"]);
  });

  it("refuses a late differing report after interruption", async () => {
    const clock = new LocalClock(1_000);
    const network = new LocalNetwork({ clock });
    const run = await start(network, ["release"], 61_000);
    const started = await report(network, run, "release", undefined);
    expect(started.status, JSON.stringify(started.data)).toBe(200);
    await clock.advanceTo(61_000);
    const inspected = await call(network, "compensation.get", { id: run.id });
    expect(inspected.data["compensation"].phase).toBe("interrupted");

    const late = await report(network, run, "release", "completed");
    expect(late.status).toBe(409);
    expect(late.data["code"]).toBe("compensation_closed");
    const replay = await report(network, run, "release", "unknown");
    expect(replay.status).toBe(200);
  });
});

describe("CompensationNamespace resolve", () => {
  it("refuses an unknown action outcome before sending", async () => {
    const network = new LocalNetwork();
    const namespace = new CompensationNamespace(network);
    await expect(
      namespace.resolve("missing-run", {
        actionId: "release",
        resolution: "mark_completed",
        actionOutcome: "unknown" as never,
      }),
    ).rejects.toThrow(RangeError);
  });
});
