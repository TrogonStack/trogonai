const assert = require("node:assert/strict");
const {signIn} = require("./session.cjs");

module.exports = async function editInspectorTasks(browser) {
  const endpoint = process.env.BOARD_ENDPOINT;
  const base = endpoint + "/v1/boards/" + process.env.BOARD_ID;
  const ownerHeaders = {Authorization: "Bearer " + process.env.BOARD_TOKEN, "Content-Type": "application/json"};
  async function request(path, data) {
    const response = await fetch(base + path, {method: data ? "POST" : "GET", headers: ownerHeaders, body: data && JSON.stringify(data)});
    assert.equal(response.status, 200, "fixture request " + path + (data?.grant ? " grant " + data.grant.id : ""));
    return response.json();
  }
  async function grant(person, permissions, id = "inspector-task-edit-" + person) {
    await request(":mutate", {grant: {id, pattern: "task-editing", grantee: {person}, permissions}});
  }
  const managerRights = ["PERMISSION_READ", "PERMISSION_POST", "PERMISSION_MANAGE"];
  await grant("owner", managerRights);
  await grant("observer", ["PERMISSION_READ", "PERMISSION_POST"]);
  const prerequisite = await request("/tasks:change", {create: {post: {channel: "task-editing", content: {markdown: "Task editing prerequisite."}}}});
  const task = await request("/tasks:change", {create: {post: {channel: "task-editing", content: {markdown: "Task metadata edited in the inspector."}}, assignee: "owner"}});
  const path = "/threads/" + task.threadId;
  const mutation = base + path + "/task:change";
  const url = endpoint + "/board/inspect?" + new URLSearchParams({board: process.env.BOARD_ID, view: "tasks", thread: task.threadId});
  const owner = await browser.newPage();
  const observer = await browser.newPage();
  for (const page of [owner, observer]) page.setDefaultTimeout(6000);
  const idle = page => page.locator("#workspace:not([aria-busy])").waitFor();
  const details = page => page.getByRole("region", {name: "Task details", exact: true});
  const assignment = owner.locator("#task-assignment-form");
  const needs = owner.locator("#task-needs-form");
  async function connect(page, token) {
    await signIn(page, token);
    await page.goto(url);
    await page.getByRole("button", {name: "Connect", exact: true}).click();
    await details(page).waitFor();
    await idle(page);
  }
  async function save(form, name) {
    const response = owner.waitForResponse(result => result.url() === mutation);
    await form.getByRole("button", {name, exact: true}).click();
    const result = await response;
    await idle(owner);
    return result;
  }
  let phase = "assignment retry";
  try {
    await connect(owner, process.env.BOARD_TOKEN);
    await connect(observer, process.env.BOARD_OBSERVER_TOKEN);
    await details(owner).getByRole("button", {name: "Change assignment", exact: true}).click();
    await assignment.getByLabel("Assignee actor ID", {exact: true}).fill("observer");
    await details(owner).getByRole("button", {name: "Edit dependencies", exact: true}).click();
    await needs.getByLabel("Dependency task IDs", {exact: true}).fill("#" + prerequisite.threadId + ", " + prerequisite.threadId);
    assert.equal(await details(observer).getByRole("button", {name: "Change assignment", exact: true}).isVisible(), false);
    const attempts = [];
    await owner.route("**" + path + "/task:change", async route => {
      attempts.push(route.request().postDataJSON());
      const response = await route.fetch();
      assert.equal(response.status(), 200);
      if (attempts.length === 1) await route.fulfill({status: 503, contentType: "application/json", body: JSON.stringify({message: "Simulated lost assignment acknowledgement."})});
      else await route.fulfill({response});
    });
    assert.equal((await save(assignment, "Save assignment")).status(), 503);
    assert.equal(await assignment.getByLabel("Assignee actor ID", {exact: true}).inputValue(), "observer");
    assert.equal((await save(assignment, "Save assignment")).status(), 200);
    assert.deepEqual(attempts[0], attempts[1]);
    await owner.unroute("**" + path + "/task:change");
    assert.equal(await needs.getByLabel("Dependency task IDs", {exact: true}).inputValue(), "#" + prerequisite.threadId + ", " + prerequisite.threadId);
    await details(observer).locator("#task-metadata").getByText("observer", {exact: true}).waitFor();

    phase = "unchanged assignment";
    const mutations = [];
    const countMutation = request => { if (request.url() === mutation) mutations.push(request.postDataJSON()); };
    owner.on("request", countMutation);
    await details(owner).getByRole("button", {name: "Change assignment", exact: true}).click();
    await request(path + "/task:change", {assign: {assignee: "owner"}});
    await details(owner).locator("#task-metadata").getByText("owner", {exact: true}).waitFor();
    assert.equal(await assignment.getByLabel("Assignee actor ID", {exact: true}).inputValue(), "observer");
    await assignment.getByRole("button", {name: "Save assignment", exact: true}).click();
    await idle(owner);
    await assignment.waitFor({state: "hidden"});
    assert.equal(mutations.length, 0);
    owner.off("request", countMutation);
    assert.equal((await request(path)).task.assignee, "owner");
    await request(path + "/task:change", {assign: {assignee: "observer"}});
    await details(observer).locator("#task-metadata").getByText("observer", {exact: true}).waitFor();

    phase = "assignment during a claim";
    await details(observer).getByRole("button", {name: "Claim task", exact: true}).click();
    await details(observer).getByText("Claimed in this tab.", {exact: true}).waitFor();
    await needs.waitFor({state: "hidden"});
    const beforeAssignment = (await request(path)).task.lease;
    await details(owner).getByRole("button", {name: "Change assignment", exact: true}).click();
    await assignment.getByLabel("Assignee actor ID", {exact: true}).fill("owner");
    assert.equal((await save(assignment, "Save assignment")).status(), 200);
    assert.deepEqual((await request(path)).task.lease, beforeAssignment);
    await idle(observer);
    await details(observer).getByRole("button", {name: "Release task", exact: true}).click();
    await needs.waitFor({state: "visible"});
    assert.equal(await needs.getByLabel("Dependency task IDs", {exact: true}).inputValue(), "#" + prerequisite.threadId + ", " + prerequisite.threadId);
    assert.equal((await save(needs, "Save dependencies")).status(), 200);
    assert.deepEqual((await request(path)).task.needs, [prerequisite.threadId]);
    await details(owner).getByText("Waiting", {exact: true}).waitFor();

    phase = "dependency validation";
    await details(owner).getByRole("button", {name: "Edit dependencies", exact: true}).click();
    await needs.getByLabel("Dependency task IDs", {exact: true}).fill(task.threadId);
    assert.equal((await save(needs, "Save dependencies")).ok(), false);
    assert.equal(await needs.getByLabel("Dependency task IDs", {exact: true}).inputValue(), task.threadId);
    assert.deepEqual((await request(path)).task.needs, [prerequisite.threadId]);
    await needs.getByLabel("Dependency task IDs", {exact: true}).fill("");
    assert.equal((await save(needs, "Save dependencies")).status(), 200);
    assert.deepEqual((await request(path)).task.needs || [], []);
    await details(owner).getByText("Ready", {exact: true}).waitFor();
    phase = "unchanged dependencies";
    mutations.length = 0;
    owner.on("request", countMutation);
    await details(owner).getByRole("button", {name: "Edit dependencies", exact: true}).click();
    await needs.getByRole("button", {name: "Save dependencies", exact: true}).click();
    await idle(owner);
    await needs.waitFor({state: "hidden"});
    assert.equal(mutations.length, 0);
    owner.off("request", countMutation);
    phase = "unassignment";
    await details(owner).getByRole("button", {name: "Unassign task", exact: true}).click();
    await idle(owner);
    assert.equal((await request(path)).task.assignee, undefined);

    await details(owner).getByRole("button", {name: "Change assignment", exact: true}).click();
    await assignment.getByLabel("Assignee actor ID", {exact: true}).fill("observer");
    phase = "revocation preserves draft";
    const accessUrl = base + path + "?includeTaskAccess=true";
    const beforeRevocation = await request(path + "?includeTaskAccess=true");
    await owner.route(accessUrl, route => route.fulfill({json: beforeRevocation}));
    await request(":mutate", {revokeGrantId: "inspector-task-edit-owner"});
    await grant("owner", ["PERMISSION_READ"], "inspector-task-edit-readonly-owner");
    assert.equal((await save(assignment, "Save assignment")).status(), 403);
    await owner.unroute(accessUrl);
    assert.equal(await assignment.getByLabel("Assignee actor ID", {exact: true}).inputValue(), "observer");
    assert.equal((await request(path)).task.assignee, undefined);
    await request(":mutate", {revokeGrantId: "inspector-task-edit-readonly-owner"});
    await grant("owner", managerRights, "inspector-task-edit-restored-owner");
    await owner.getByRole("navigation", {name: "Channels"}).getByRole("button", {name: "Tasks", exact: true}).click();
    await idle(owner);
    await owner.locator("#threads").getByRole("button", {name: "Task metadata edited in the inspector.", exact: true}).click();
    await assignment.waitFor({state: "visible"});
    assert.equal(await assignment.getByLabel("Assignee actor ID", {exact: true}).inputValue(), "observer");
  } catch (error) {
    error.message = "Inspector task editing (" + phase + "): " + error.message;
    throw error;
  } finally {
    await Promise.all([owner.close(), observer.close()]);
  }
};
