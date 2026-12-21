import assert from "node:assert/strict";

export async function verifyTerminal(page, recordRun) {
  const endpoint = new URL(page.url()).origin;
  const gatewayWsUrl = endpoint.replace(/^http/, "ws");
  const lease_id = "lease-fixture";
  const terminal_id = "shell-fixture";
  const requests = [];
  const panel = page.locator("#task-terminal");
  const watch = panel.getByRole("button", {name: "View terminal"});
  const write = panel.getByRole("button", {name: "Resume with input"});
  const refs = {terminal: "sandbox-terminal:" + lease_id + ":" + terminal_id};
  assert.equal(await panel.isVisible(), false);
  // With no worker answering, Board's real probe refuses the recorded run.
  const unverified = {terminal: "sandbox-terminal:" + lease_id + ":shell-unverified"};
  const refused = page.waitForResponse(response => response.url().endsWith("/live-run"));
  await recordRun(unverified);
  assert.deepEqual(await (await refused).json(), {verified: false, reason: "unavailable"});
  assert.equal(await panel.isVisible(), false);
  // A stand-in for a live worker answers for the run the thread records, or
  // for a stale claim.
  let worker = "live";
  let instance = "worker-fixture";
  await page.route("**/live-run", async route => {
    const recorded = await route.fetch({url: route.request().url().replace(/\/live-run$/, "")});
    const {task} = await recorded.json();
    const epoch = worker === "stale" ? String(BigInt(task.lease.epoch) - 1n) : task.lease.epoch;
    await route.fulfill({json: {
      verified: true, epoch, session: task.session, terminal: task.liveRun.terminal, instance,
      checkedAtMs: String(Date.now()),
    }});
  });
  await recordRun(refs);
  await watch.waitFor();
  let rejectUpgrade = true;
  await page.routeWebSocket(gatewayWsUrl + "/v1/ws", socket => {
    if (rejectUpgrade) {
      rejectUpgrade = false;
      return socket.close();
    }
    const emit = event => socket.send(JSON.stringify({kind: "event", stream_id: terminal_id, event}));
    socket.onMessage(message => {
      const {id, tool, payload} = JSON.parse(message);
      requests.push({tool, payload});
      if (tool === "sandbox_terminal_attach") {
        socket.send(JSON.stringify({kind: "response", id, result: {
          outcome: "opened", terminal_id, persistent: true, read_only: payload.read_only,
        }}));
        if (payload.read_only) {
          emit({type: "resync", from_seq: 2});
          emit({type: "data", seq: 2, data: btoa("first")});
        } else {
          emit({type: "data", seq: 3, data: btoa(" second")});
        }
      } else if (tool === "sandbox_terminal_input") {
        socket.send(JSON.stringify({kind: "response", id, result: {outcome: "done"}}));
        emit({type: "data", seq: 4, data: payload.data});
      }
    });
  });
  await watch.click();
  await panel.getByText("Sandbox sign-in or gateway unavailable.").waitFor();
  await watch.click();
  await panel.getByText("first", {exact: true}).waitFor();
  await panel.getByRole("alert").waitFor();
  assert.equal(await panel.getByRole("textbox").isVisible(), false);
  assert.deepEqual(requests[0], {tool: "sandbox_terminal_attach", payload: {lease_id, terminal_id, read_only: true}});
  await panel.getByRole("button", {name: "Detach"}).click();
  await write.click();
  await panel.getByText("first second", {exact: true}).waitFor();
  assert.deepEqual(requests.slice(1), [
    {tool: "sandbox_terminal_detach", payload: {terminal_id}},
    {tool: "sandbox_terminal_attach", payload: {lease_id, terminal_id, read_only: false, resume_from: 2}},
  ]);
  await panel.getByRole("textbox").fill("pwd");
  await panel.getByRole("button", {name: "Send line"}).click();
  await panel.getByText("first secondpwd", {exact: true}).waitFor();
  assert.deepEqual(requests.at(-1), {tool: "sandbox_terminal_input", payload: {terminal_id, data: btoa("pwd\n")}});
  // Another process answering for the same run ends the attachment and its
  // output, and only a fresh attach resumes.
  instance = "worker-replacement";
  const beforeReplacement = requests.length;
  await panel.getByRole("textbox").fill("ls");
  await panel.getByRole("button", {name: "Send line"}).click();
  await panel.getByText("The task's agent process changed. Attach again to continue.").waitFor();
  assert.equal(await page.locator("#terminal-log").isVisible(), false);
  assert.equal(await page.locator("#terminal-log").textContent(), "");
  assert.equal(await panel.getByRole("textbox").isVisible(), false);
  while (requests.length === beforeReplacement) await new Promise(resolve => setTimeout(resolve, 20));
  assert.deepEqual(requests.slice(beforeReplacement), [{tool: "sandbox_terminal_detach", payload: {terminal_id}}]);
  await watch.click();
  await panel.getByText("first", {exact: true}).waitFor();
  assert.deepEqual(requests.at(-1), {tool: "sandbox_terminal_attach", payload: {lease_id, terminal_id, read_only: true}});
  // Attaching probes again; a process answering for another claim is refused.
  await panel.getByRole("button", {name: "Detach"}).click();
  worker = "stale";
  const attached = requests.length;
  await watch.click();
  await panel.waitFor({state: "hidden"});
  assert.equal(await page.locator("#terminal-log").textContent(), "");
  assert.match(await page.locator("#terminal-status").textContent(), /agent process does not answer/);
  assert.equal(requests.slice(attached).some(({tool}) => tool === "sandbox_terminal_attach"), false);
  await recordRun({terminal: "ordinary-acp-reference"});
  await panel.waitFor({state: "hidden"});
  await page.waitForFunction(() => document.getElementById("terminal-log").textContent === "");
  assert.equal(requests.some(({tool}) => tool === "sandbox_terminal_close"), false);
}
