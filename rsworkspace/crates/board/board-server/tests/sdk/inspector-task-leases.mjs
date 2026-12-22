import assert from "node:assert/strict";
import { signIn } from "./session.mjs";

export default async function inspectorTaskLeases(browser) {
  const endpoint = process.env.BOARD_ENDPOINT;
  const base = endpoint + "/v1alpha1/boards/" + process.env.BOARD_ID;
  const ownerToken = process.env.BOARD_TOKEN;
  const observerToken = process.env.BOARD_OBSERVER_TOKEN;
  async function request(path, data, token = ownerToken) {
    const response = await fetch(base + path, {
      method: data ? "POST" : "GET",
      headers: {Authorization: "Bearer " + token, "Content-Type": "application/json"},
      body: data && JSON.stringify(data),
    });
    assert.equal(response.status, 200, "fixture request " + path);
    return response.json();
  }
  for (const person of ["owner", "observer"]) {
    await request(":mutate", {grant: {id: "inspector-leases-" + person, pattern: "task-leases",
      grantee: {person}, permissions: ["PERMISSION_READ", "PERMISSION_POST", ...(person === "owner" ? ["PERMISSION_MANAGE"] : [])]}});
  }
  const created = await request("/tasks:change", {create: {post: {channel: "task-leases", content: {markdown: "Lease controls in the inspector."}}}});
  const path = "/threads/" + created.threadId;
  const mutation = "/tasks/" + created.taskId + ":change";
  const url = endpoint + "/board/inspect?" + new URLSearchParams({board: process.env.BOARD_ID, view: "tasks", thread: created.threadId});
  const owner = await browser.newPage();
  const sameActor = await browser.newPage();
  const observer = await browser.newPage();
  for (const page of [owner, sameActor, observer]) page.setDefaultTimeout(6000);
  async function connect(page, token, destination = url) {
    await signIn(page, token);
    await page.goto(destination);
    await page.getByRole("button", {name: "Connect", exact: true}).click();
    await page.getByRole("region", {name: "Task details", exact: true}).waitFor();
    await page.locator("#workspace:not([aria-busy])").waitFor();
  }
  const details = page => page.getByRole("region", {name: "Task details", exact: true});
  const controls = page => page.getByRole("region", {name: "Task lease", exact: true});
  const idle = page => page.locator("#workspace:not([aria-busy])").waitFor();
  const threadRead = response => new URL(response.url()).pathname === new URL(base + path).pathname;
  let phase = "opening the task";
  try {
    await connect(owner, ownerToken);
    await controls(owner).getByRole("button", {name: "Claim task", exact: true}).waitFor();
    await connect(sameActor, ownerToken);
    await connect(observer, observerToken);
    await controls(owner).getByLabel("Lease duration (seconds)").fill("60");

    phase = "claim acknowledgement retry";
    const attempts = [];
    let claimed;
    await owner.route("**" + mutation, async route => {
      attempts.push(route.request().postDataJSON());
      const response = await route.fetch();
      assert.equal(response.status(), 200);
      if (!claimed) {
        claimed = await response.json();
        await route.fulfill({status: 503, contentType: "application/json", body: JSON.stringify({message: "Simulated lost lease acknowledgement."})});
      } else await route.fulfill({response});
    });
    await controls(owner).getByRole("button", {name: "Claim task", exact: true}).click();
    await owner.getByRole("status").filter({hasText: "Simulated lost lease acknowledgement."}).waitFor();
    await idle(owner);
    await controls(sameActor).getByText("Claimed in another tab.", {exact: true}).waitFor();
    await controls(observer).getByText("Claimed by owner.", {exact: true}).waitFor();
    assert.equal(await controls(sameActor).getByRole("button", {name: "Release task", exact: true}).isVisible(), false);
    assert.equal(await controls(observer).getByRole("button", {name: "Renew lease", exact: true}).isVisible(), false);
    await controls(owner).getByRole("button", {name: "Retry claim", exact: true}).click();
    await controls(owner).getByText("Claimed in this tab.", {exact: true}).waitFor();
    assert.equal(attempts.length, 2);
    assert.deepEqual(attempts[0], attempts[1]);
    await owner.unroute("**" + mutation);

    phase = "live lease renewal";
    await controls(owner).getByLabel("Lease duration (seconds)").fill("120");
    const observedRenewal = sameActor.waitForResponse(async response => {
      if (!threadRead(response) || !response.ok()) return false;
      const lease = (await response.json()).task?.lease;
      return lease && BigInt(lease.expiresAtMs) > BigInt(claimed.lease.expiresAtMs);
    }).catch(error => { throw Error("other-tab renewed lease read: " + error.message); });
    const renewedResponse = owner.waitForResponse(response => response.url() === base + mutation)
      .catch(error => { throw Error("native renew response: " + error.message); });
    await controls(owner).getByRole("button", {name: "Renew lease", exact: true}).click();
    const renewed = await (await renewedResponse).json();
    assert.equal(renewed.lease.epoch, claimed.lease.epoch);
    assert.ok(BigInt(renewed.lease.expiresAtMs) > BigInt(claimed.lease.expiresAtMs));
    const live = await (await observedRenewal).json();
    assert.equal(live.task.lease.expiresAtMs, renewed.lease.expiresAtMs);
    await idle(owner);
    phase = "invalid renewal retains tab ownership";
    await controls(owner).getByLabel("Lease duration (seconds)").fill("1");
    const invalidRenewal = owner.waitForResponse(response => response.url() === base + mutation);
    await controls(owner).getByRole("button", {name: "Renew lease", exact: true}).click();
    assert.equal((await invalidRenewal).ok(), false);
    await idle(owner);
    await controls(owner).getByText("Claimed in this tab.", {exact: true}).waitFor();
    await controls(owner).getByRole("button", {name: "Release task", exact: true}).waitFor();
    assert.equal((await request(path)).task.lease.epoch, renewed.lease.epoch);
    phase = "release acknowledgement retry";
    const releaseAttempts = [];
    await owner.route("**" + mutation, async route => {
      releaseAttempts.push(route.request().postDataJSON());
      const response = await route.fetch();
      assert.equal(response.status(), 200);
      if (releaseAttempts.length === 1) {
        await route.fulfill({status: 503, contentType: "application/json", body: JSON.stringify({message: "Simulated lost release acknowledgement."})});
      } else await route.fulfill({response});
    });
    await controls(owner).getByRole("button", {name: "Release task", exact: true}).click();
    await owner.getByRole("status").filter({hasText: "Simulated lost release acknowledgement."}).waitFor();
    await idle(owner);
    await controls(owner).getByRole("button", {name: "Retry release", exact: true}).click();
    await controls(owner).getByRole("button", {name: "Claim task", exact: true}).waitFor();
    assert.deepEqual(releaseAttempts[0], releaseAttempts[1]);
    await owner.unroute("**" + mutation);
    await controls(observer).getByRole("button", {name: "Claim task", exact: true}).waitFor();

    phase = "another actor claims the task";
    await controls(observer).getByRole("button", {name: "Claim task", exact: true}).click();
    await controls(observer).getByText("Claimed in this tab.", {exact: true}).waitFor();
    await controls(owner).getByText("Claimed by observer.", {exact: true}).waitFor();
    assert.equal(await controls(owner).getByRole("button", {name: "Release task", exact: true}).isVisible(), false);
    await idle(observer);
    await controls(observer).getByRole("button", {name: "Release task", exact: true}).click();
    await controls(owner).getByRole("button", {name: "Claim task", exact: true}).waitFor();
    await idle(owner);
    // The invalid renewal left one second in this tab. Keep the lease alive until the explicit replacement.
    await controls(owner).getByLabel("Lease duration (seconds)").fill("60");
    await controls(owner).getByRole("button", {name: "Claim task", exact: true}).click();
    await controls(owner).getByText("Claimed in this tab.", {exact: true}).waitFor();
    await idle(owner);

    phase = "stale epoch is fenced";
    const stale = await request(path + "?includeTaskAccess=true");
    const frozenRead = new RegExp("/threads/" + created.threadId + "(?:\\?.*)?$");
    let freezeReads = true;
    await owner.route(frozenRead, route => freezeReads
      ? route.fulfill({status: 200, contentType: "application/json", body: JSON.stringify(stale)})
      : route.continue());
    await request(mutation, {release: {epoch: stale.task.lease.epoch}});
    const replacement = await request(mutation, {claim: {leaseMs: 60000}});
    assert.ok(BigInt(replacement.lease.epoch) > BigInt(stale.task.lease.epoch));
    await idle(owner);
    const [refused] = await Promise.all([
      owner.waitForResponse(response => response.url() === base + mutation && response.request().method() === "POST"),
      controls(owner).getByRole("button", {name: "Release task", exact: true}).click(),
    ]);
    freezeReads = false;
    assert.equal(refused.request().postDataJSON().release.epoch, stale.task.lease.epoch);
    assert.equal(refused.ok(), false);
    assert.equal((await refused.json()).message, "current task lease is required");
    await idle(owner);
    assert.equal((await request(path)).task.lease.epoch, replacement.lease.epoch);
    await owner.unroute(frozenRead);

    phase = "reload loses tab ownership";
    await connect(owner, ownerToken);
    await controls(owner).getByText("Claimed in another tab.", {exact: true}).waitFor();
    assert.equal(await controls(owner).getByRole("button", {name: "Renew lease", exact: true}).isVisible(), false);
    assert.equal(await controls(owner).getByRole("button", {name: "Release task", exact: true}).isVisible(), false);
    phase = "lease expiry restores claim";
    await request(mutation, {release: {epoch: replacement.lease.epoch}});
    await controls(owner).getByRole("button", {name: "Claim task", exact: true}).waitFor();
    await controls(owner).getByLabel("Lease duration (seconds)").fill("1");
    await controls(owner).getByRole("button", {name: "Claim task", exact: true}).click();
    await controls(owner).getByText("Claimed in this tab.", {exact: true}).waitFor();
    await controls(owner).getByRole("button", {name: "Claim task", exact: true}).waitFor();
    assert.equal(await controls(owner).getByRole("button", {name: "Release task", exact: true}).isVisible(), false);

    phase = "assignment eligibility";
    const assigned = await request("/tasks:change", {create: {post: {channel: "task-leases", content: {markdown: "Assigned lease eligibility."}}, assignee: "owner"}});
    const assignedUrl = new URL(url);
    assignedUrl.searchParams.set("thread", assigned.threadId);
    await connect(observer, observerToken, assignedUrl.href);
    assert.equal(await details(observer).getByRole("button", {name: "Claim task", exact: true}).isVisible(), false);
  } catch (error) {
    error.message = "Inspector task leases (" + phase + "): " + error.message;
    throw error;
  } finally {
    await Promise.all([owner.close(), sameActor.close(), observer.close()]);
  }
};
