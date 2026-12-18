// Default to a retained local product packet. Explicitly opt in to fresh provider runs.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { once } from "node:events";
import { createRequire } from "node:module";
import { createServer } from "node:net";
import { createInterface } from "node:readline";
import test from "node:test";
import { setTimeout as delay } from "node:timers/promises";

const require = createRequire(
  new URL("../../../tsworkspace/apps/console/package.json", import.meta.url),
);
const { JSDOM } = require("jsdom");

const providers = process.env.VERIFY_DASHBOARD_PROVIDERS === "1";

async function until(check, attempts = 600, interval = 100) {
  for (let i = 0; i < attempts; i++) {
    if (await check()) return;
    await delay(interval);
  }
  assert.fail("Dashboard stopped advancing");
}

test(
  "isolated rehearsal reaches route and containment through the web controls",
  { timeout: providers ? 2400000 : 240000 },
  async (t) => {
    if (providers) assert.ok(process.env.ATLAS_CHECKOUT, "Supply the local Atlas checkout");
    const socket = createServer().listen(0, "127.0.0.1");
    await once(socket, "listening");
    const port = socket.address().port;
    socket.close();
    await once(socket, "close");
    const base = "http://127.0.0.1:" + port;
    const name = "test-" + randomBytes(8).toString("hex");
    const service = spawn(
      "python3",
      [
        "-B",
        "projects/verification-platform/dashboard.py",
        "--session",
        name,
        "--port",
        String(port),
        ...(providers ? ["--atlas", process.env.ATLAS_CHECKOUT, "--providers"] : []),
      ],
      { stdio: ["ignore", "ignore", "pipe"] },
    );
    let providerFailure;
    const lines = createInterface({ input: service.stderr });
    lines.on("line", (line) => {
      const step = line.match(/^Local report check failed at line (\d+)$/);
      if (step) providerFailure = "Provider check stopped at script line " + step[1];
      if (line.startsWith("Provider outcome incomplete"))
        providerFailure ??= "Incomplete provider receipts";
    });
    const exited = once(service, "exit");
    t.after(async () => {
      if (service.exitCode === null) service.kill("SIGTERM");
      await exited;
    });
    const project = async () => (await fetch(base + "/api/project")).json();
    await until(async () => {
      assert.equal(service.exitCode, null, "Check CLI, producer and product prerequisites");
      return fetch(base).then(
        (r) => r.ok,
        () => false,
      );
    });
    const initial = await project();
    assert.equal(initial.mode, "rehearsal");
    assert.equal(initial.position, 0);
    const dom = new JSDOM(await (await fetch(base)).text(), {
      url: base,
      runScripts: "outside-only",
      pretendToBeVisual: true,
    });
    const { window } = dom;
    t.after(() => window.close());
    const find = (selector) => window.document.querySelector(selector);
    const count = (selector) => window.document.querySelectorAll(selector).length;
    window.fetch = (path, opts = {}) =>
      fetch(base + path, {
        ...opts,
        headers: { ...opts.headers, Origin: base },
        signal: AbortSignal.timeout(providers ? 180000 : 60000),
      });
    window.HTMLDialogElement.prototype.showModal = function () {
      this.open = true;
    };
    window.HTMLDialogElement.prototype.close = function () {
      this.open = false;
    };
    window.eval(await (await fetch(base + "/app.js")).text());
    const visible = async (selector) => until(() => !!find(selector));
    const go = async (hash) => {
      window.location.hash = hash;
      await visible('nav a[aria-current][href="#' + hash + '"]');
    };
    const click = async (intent) => {
      const button = '[data-action="' + intent + '"]';
      await visible(button);
      find(button).click();
      assert.ok(find("dialog").open);
      const before = await project();
      find("#confirm").click();
      await until(async () => {
        assert.equal(find("#alert").textContent, "");
        const after = await project();
        return !after.busy && after.position > before.position;
      });
    };
    await visible('[data-action="resume"]');
    find('[data-action="resume"]').click();
    find("[data-close]").click();
    assert.equal((await project()).position, 0);
    await click("resume");
    for (const stage of [
      "design-admission",
      "design-review",
      "source-admission",
      "source-review",
      "release-review",
    ]) {
      assert.equal((await project()).progress.stage, stage);
      await click("approve");
      if (providers && stage === "design-review") {
        const request = await project();
        assert.equal(request.progress.stage, "implementation");
        assert.equal(request.receipts.at(-1).event, "ImplementationRequested");
        await until(
          async () => {
            assert.equal(service.exitCode, null, "Board or Harness stopped");
            return (await project()).progress?.stage === "source-admission";
          },
          1400,
          1000,
        );
      }
    }
    const done = await project();
    assert.equal(done.progress.stage, "complete");
    assert.equal(done.target.phase, "routed");
    assert.equal(done.proof.claims["source-proof"].reusable, true);
    await visible('[data-action="incident"]');
    assert.equal(count(".node"), 10);
    assert.ok(count(".tracer") >= 8);
    for (const tab of ["claims", "tasks", "checks", "evidence", "releases"]) {
      await go(tab);
      await visible("[data-row]");
      if (tab === "evidence") assert.equal(count("[data-row]"), 7);
      find("[data-row]").click();
      assert.ok(find("dialog").open);
      assert.ok(find("#dialog-title").textContent);
      find("[data-close]").click();
    }
    await go("runtime");
    if (providers) {
      await until(
        async () => {
          assert.equal(service.exitCode, null, "Provider exercise stopped");
          if (providerFailure) assert.fail(providerFailure);
          return count("#content [data-row]") === 2;
        },
        600,
        1000,
      );
      const { reports, missing_reports } = await project();
      assert.equal(missing_reports, 0);
      assert.deepEqual(reports.map((r) => r.provider).sort(), ["kubernetes", "wasmcloud"]);
      for (const r of reports) {
        assert.equal(r.phase, "completed");
        assert.ok(r.cleaned && r.result && r.archived);
        assert.equal(r.comparison.schedule_id, r.schedule);
        assert.equal(r.comparison.position, done.position);
        assert.equal(r.comparison.artifact, done.target.artifact_ref);
        assert.equal(r.comparison.deployment, done.target.deployment_ref);
        assert.equal(r.comparison.generation, done.target.generation);
      }
      for (const row of window.document.querySelectorAll("#content [data-row]")) {
        row.click();
        assert.match(find("dialog").textContent, /matched this deployment/);
        find("[data-close]").click();
      }
    } else {
      assert.equal(count("#content [data-row]"), 0);
    }
    await go("journal");
    assert.equal(count("#content .event"), done.position);
    find("#query").value = "DeploymentCompleted";
    find("#query").dispatchEvent(new window.Event("input"));
    assert.equal(count("#content .event"), 1);
    find("#content .event").click();
    assert.match(find("dialog").textContent, /wf-complete/);
    find("[data-close]").click();
    await go("overview");
    const incident = (incarnation) =>
      fetch(base + "/api/action", {
        method: "POST",
        headers: {
          Origin: base,
          "Content-Type": "application/json",
          "X-Verification-Action": "review",
        },
        body: JSON.stringify({
          intent: "incident",
          project: done.project,
          incarnation,
          stage: "complete",
          position: done.position,
        }),
      });
    assert.equal((await incident("a different journal")).status, 409);
    assert.equal((await project()).position, done.position);
    await click("incident");
    const result = await project();
    assert.equal(result.target.phase, "contained");
    assert.equal(result.proof.claims["source-proof"].reusable, false);
    await go("findings");
    assert.equal(count("#content .table-row"), 1);
    const stale = await incident(done.incarnation);
    assert.equal(stale.status, 409);
    assert.equal((await project()).position, result.position);
  },
);
