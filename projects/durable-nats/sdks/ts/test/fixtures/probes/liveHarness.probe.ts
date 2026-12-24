import { writeFile } from "node:fs/promises";
import { afterAll, describe, expect, it } from "vitest";
import { LiveHarness } from "../../helpers/liveHarness.ts";

const harness = new LiveHarness();
const mode = process.env["PROBE_MODE"] ?? "pass";

afterAll(async () => {
  await harness.close();
});

describe("live harness probe", () => {
  it(`runs in ${mode} mode`, async () => {
    const engine = await harness.start();
    const output = process.env["PROBE_OUT"];
    if (output) {
      await writeFile(
        output,
        JSON.stringify({
          runId: engine.runId,
          recordPath: engine.recordPath,
          containerName: engine.containerName,
          containerId: engine.containerId,
          enginePid: engine.enginePid,
          natsUrl: engine.natsUrl,
        }),
      );
    }
    if (mode === "fail") {
      expect(engine.runId).toBe("deliberate-failure");
    } else if (mode === "hang") {
      await new Promise(() => undefined);
    } else {
      expect(engine.runId).toBeTruthy();
    }
  }, 300_000);
});
