/**
 * schedule.test.ts
 *
 * Tests schedule creation, retrieval, and deletion via LocalNetwork.
 * Uses LocalNetwork; no Docker required.
 */

import { describe, it, expect } from "vitest";
import { Client } from "../src/client.js";

describe("ScheduleNamespace (local backend)", () => {
  it("creates and retrieves a schedule", async () => {
    const r = Client.local({ group: "sched-test" });

    const schedule = await r.schedules.create({
      id: "my-schedule",
      cron: "* * * * *",
      promiseTimeout: Date.now() + 60_000,
    });

    expect(schedule.id).toBe("my-schedule");
    expect(schedule.cron).toBe("* * * * *");

    const fetched = await r.schedules.get("my-schedule");
    expect(fetched.id).toBe("my-schedule");
  });

  it("is idempotent for duplicate schedule.create", async () => {
    const r = Client.local({ group: "sched-idem" });

    await r.schedules.create({
      id: "idem-sched",
      cron: "0 * * * *",
      promiseTimeout: Date.now() + 3600_000,
    });

    const s2 = await r.schedules.create({
      id: "idem-sched",
      cron: "0 * * * *",
      promiseTimeout: Date.now() + 3600_000,
    });

    expect(s2.id).toBe("idem-sched");
  });

  it("deletes a schedule", async () => {
    const r = Client.local({ group: "sched-del" });

    await r.schedules.create({
      id: "to-delete",
      cron: "* * * * *",
      promiseTimeout: Date.now() + 60_000,
    });

    await r.schedules.delete("to-delete");

    await expect(r.schedules.get("to-delete")).rejects.toThrow();
  });

  it("supports custom promiseId template", async () => {
    const r = Client.local({ group: "sched-tmpl" });

    const s = await r.schedules.create({
      id: "tmpl-sched",
      cron: "0 0 * * *",
      promiseId: "{{.id}}/{{.timestamp}}",
      promiseTimeout: Date.now() + 86400_000,
    });

    expect(s.promiseId).toBe("{{.id}}/{{.timestamp}}");
  });
});
