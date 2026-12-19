const assert = require("node:assert/strict");
const {signIn} = require("./session.cjs");

module.exports = async function createInspectorTasks(browser) {
  const endpoint = process.env.BOARD_ENDPOINT;
  const boardUrl = endpoint + "/v1/boards/" + process.env.BOARD_ID;
  const headers = {Authorization: "Bearer " + process.env.BOARD_TOKEN, "Content-Type": "application/json"};
  const prerequisiteResponse = await fetch(boardUrl + "/tasks:change", {
    method: "POST", headers,
    body: JSON.stringify({create: {post: {channel: "task-composer", content: {markdown: "Composer prerequisite."}}}}),
  });
  assert.equal(prerequisiteResponse.status, 200);
  const prerequisite = await prerequisiteResponse.json();
  const page = await browser.newPage();
  page.setDefaultTimeout(6000);
  try {
    await signIn(page, process.env.BOARD_TOKEN);
    await page.goto(endpoint + "/board/inspect?" + new URLSearchParams({board: process.env.BOARD_ID, channel: "task-composer"}));
    await page.getByRole("button", {name: "Connect", exact: true}).click();
    const form = page.locator("#post");
    await form.getByLabel("Create as task", {exact: true}).check();
    await form.getByLabel("Task description", {exact: true}).fill("A task from the channel composer.");
    await form.getByLabel("Post labels", {exact: true}).fill("priority=high\nkind=release");
    await form.getByText("Task options", {exact: true}).click();
    await form.getByLabel("Task dependencies", {exact: true}).fill("#" + prerequisite.threadId + ", " + prerequisite.threadId);
    await form.getByLabel("Assign task to", {exact: true}).fill("observer");

    const attempts = [];
    let firstReceipt;
    await page.route("**/tasks:change", async route => {
      attempts.push(route.request().postDataJSON());
      const response = await route.fetch();
      assert.equal(response.status(), 200);
      if (!firstReceipt) {
        firstReceipt = await response.json();
        await route.fulfill({status: 503, contentType: "application/json", body: JSON.stringify({message: "Simulated lost acknowledgement."})});
      } else await route.fulfill({response});
    });
    const create = form.getByRole("button", {name: "Create task", exact: true});
    await create.click();
    await page.getByRole("status").filter({hasText: "Simulated lost acknowledgement."}).waitFor();
    assert.equal(await form.getByLabel("Task description", {exact: true}).inputValue(), "A task from the channel composer.");
    assert.equal(await form.getByLabel("Assign task to", {exact: true}).inputValue(), "observer");
    await create.click();
    const detail = page.getByRole("region", {name: "Task details", exact: true});
    await detail.getByText("Waiting", {exact: true}).waitFor();
    await detail.getByText("observer", {exact: true}).waitFor();
    await detail.getByText(prerequisite.threadId, {exact: true}).waitFor();
    assert.equal(attempts.length, 2);
    assert.equal(attempts[0].idempotencyKey, attempts[1].idempotencyKey);
    assert.deepEqual(attempts[0].create.needs, [prerequisite.threadId]);
    assert.equal(attempts[0].create.assignee, "observer");
    assert.deepEqual(attempts[0].create.post.labels, {priority: "high", kind: "release"});
    assert.equal(await form.getByLabel("Create as task", {exact: true}).isChecked(), false);
    assert.equal(await form.getByLabel("Message", {exact: true}).inputValue(), "");
    assert.equal(await form.getByLabel("Post labels", {exact: true}).inputValue(), "");
    await page.unroute("**/tasks:change");

    await page.getByRole("navigation", {name: "Channels"}).getByRole("button", {name: "Tasks", exact: true}).click();
    await form.getByRole("heading", {name: "New task", exact: true}).waitFor();
    assert.equal(await form.getByLabel("Create as task", {exact: true}).isVisible(), false);
    await form.getByLabel("Channel", {exact: true}).fill("task-draft");
    await form.getByLabel("Task description", {exact: true}).fill("A worklist draft keeps its destination.");
    await Promise.all([
      page.waitForResponse(response => new URL(response.url()).pathname === new URL(boardUrl + "/threads/" + firstReceipt.threadId).pathname),
      page.locator("#threads").getByRole("button", {name: "A task from the channel composer.", exact: true}).click(),
    ]);
    await page.locator("#workspace:not([aria-busy])").waitFor();
    await detail.getByText("Waiting", {exact: true}).waitFor();
    assert.equal(await form.getByLabel("Channel", {exact: true}).inputValue(), "task-draft");
    const filters = page.locator("#task-filters");
    await filters.getByLabel("Task channel", {exact: true}).fill("operations");
    await filters.getByRole("button", {name: "Filter tasks", exact: true}).click();
    await page.locator("#workspace:not([aria-busy])").waitFor();
    assert.equal(await form.getByLabel("Channel", {exact: true}).inputValue(), "task-draft");
    assert.equal(await form.getByLabel("Task description", {exact: true}).inputValue(), "A worklist draft keeps its destination.");
    await filters.getByLabel("Task channel", {exact: true}).fill("");
    await filters.getByRole("button", {name: "Filter tasks", exact: true}).click();
    await page.locator("#workspace:not([aria-busy])").waitFor();
    await form.getByLabel("Channel", {exact: true}).fill("task-composer");
    await form.getByLabel("Task description", {exact: true}).fill("A task from the task worklist.");
    await form.getByText("Task options", {exact: true}).click();
    assert.equal(await form.getByLabel("Task dependencies", {exact: true}).inputValue(), "");
    assert.equal(await form.getByLabel("Assign task to", {exact: true}).inputValue(), "");
    let worklistReceipt;
    await page.route("**/tasks:change", async route => {
      const response = await route.fetch();
      assert.equal(response.status(), 200);
      worklistReceipt = await response.json();
      await page.route("**/threads/" + worklistReceipt.threadId + "?includeTaskAccess=true", refresh => refresh.fulfill({
        status: 503, contentType: "application/json", body: JSON.stringify({message: "Simulated refresh failure."}),
      }), {times: 1});
      await route.fulfill({response});
    }, {times: 1});
    await form.getByRole("button", {name: "Create task", exact: true}).click();
    await page.getByRole("status").filter({hasText: "Task created. Could not refresh"}).waitFor();
    assert.equal(await form.getByLabel("Task description", {exact: true}).inputValue(), "");
    await page.locator("#workspace:not([aria-busy])").waitFor();
    await page.getByRole("navigation", {name: "Channels"}).getByRole("button", {name: "Tasks", exact: true}).click();
    await page.locator("#workspace:not([aria-busy])").waitFor();
    const [reopened] = await Promise.all([
      page.waitForResponse(response => new URL(response.url()).pathname === new URL(boardUrl + "/threads/" + worklistReceipt.threadId).pathname),
      page.locator("#threads").getByRole("button", {name: "A task from the task worklist.", exact: true}).click(),
    ]);
    assert.equal(reopened.status(), 200);
    await detail.getByText("Ready", {exact: true}).waitFor();
    const listResponse = await fetch(boardUrl + "/tasks?state=all&channel=task-composer", {headers});
    assert.equal(listResponse.status, 200);
    const tasks = (await listResponse.json()).tasks;
    assert.equal(tasks.filter(task => task.threadId === firstReceipt.threadId).length, 1);
    assert.equal(tasks.filter(task => task.root.content.markdown === "A task from the task worklist.").length, 1);

    await page.getByRole("button", {name: "Disconnect", exact: true}).click();
    await signIn(page, process.env.BOARD_OBSERVER_TOKEN);
    await page.reload();
    let composerVisibleDuringReconnect;
    await page.route(url => url.pathname === new URL(boardUrl + "/threads").pathname, async route => {
      composerVisibleDuringReconnect = await form.isVisible();
      await route.continue();
    }, {times: 1});
    await page.getByRole("button", {name: "Connect", exact: true}).click();
    await form.getByLabel("Channel", {exact: true}).fill("private");
    await form.getByLabel("Task description", {exact: true}).fill("A refused task keeps the draft.");
    const rejected = page.waitForResponse(response => response.url().endsWith("/tasks:change"));
    await form.getByRole("button", {name: "Create task", exact: true}).click();
    const response = await rejected;
    assert.equal(response.request().postDataJSON().create.post.channel, "private");
    assert.equal(response.status(), 403);
    assert.equal(composerVisibleDuringReconnect, false, "the composer waits for the initial channel selection");
    await page.locator("#workspace:not([aria-busy])").waitFor();
    assert.equal(await form.getByLabel("Task description", {exact: true}).inputValue(), "A refused task keeps the draft.");
    assert.equal(await form.getByLabel("Channel", {exact: true}).inputValue(), "private");
  } finally {
    await page.close();
  }
};
