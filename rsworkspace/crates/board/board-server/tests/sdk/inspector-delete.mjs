import assert from "node:assert/strict";
import { signIn, loadPlaywright } from "./session.mjs";

const { chromium } = await loadPlaywright();

async function verify() {
  const browser = await chromium.launch({headless: true, executablePath: process.env.BOARD_TEST_CHROMIUM});
  try {
    const endpoint = process.env.BOARD_ENDPOINT;
    const board = "/v1alpha1/boards/" + process.env.BOARD_ID;
    const send = (path, action, token = process.env.BOARD_TOKEN) => fetch(endpoint + board + path, {
      method: "POST",
      headers: {"Authorization": "Bearer " + token, "Content-Type": "application/json"},
      body: JSON.stringify(action),
    });
    const root = await send("/messages:write", {post: {channel: "deletion-fixture", content: {markdown: "Deletion test thread"}}});
    assert.equal(root.status, 200);
    const {threadId} = await root.json();
    const path = "/threads/" + threadId + "/messages:write";
    const reply = await send(path, {reply: {content: {markdown: "Disposable reply"}}});
    assert.equal(reply.status, 200);
    const {messageId, revision} = await reply.json();
    const url = new URL("/board/inspect", endpoint);
    url.searchParams.set("board", process.env.BOARD_ID);
    url.searchParams.set("thread", threadId);
    const page = await browser.newPage();
    page.setDefaultTimeout(6000);
    async function connect(token) {
      await signIn(page, token);
      await page.goto(url.href);
      await page.getByRole("button", {name: "Connect", exact: true}).click();
      await page.getByRole("heading", {name: "Studio", exact: true}).waitFor();
    }
    const disposable = page.getByRole("article").filter({hasText: "Disposable reply"});
    await connect(process.env.BOARD_TOKEN);
    await disposable.getByRole("button", {name: "Delete message", exact: true}).click();
    await disposable.getByRole("button", {name: "Cancel", exact: true}).click();
    await disposable.getByRole("button", {name: "Delete message", exact: true}).click();

    await page.route("**" + path, async route => {
      const deleting = route.request().postDataJSON();
      assert.deepEqual(deleting.delete, {messageId, ifRevision: revision});
      assert.ok(deleting.idempotencyKey);
      const edit = await send(path, {edit: {messageId, ifRevision: revision, content: {markdown: "Updated before delete"}}});
      assert.equal(edit.status, 200);
      await route.continue();
    }, {times: 1});
    const stale = page.waitForResponse(response => response.url().endsWith(path));
    await disposable.getByRole("button", {name: "Confirm delete", exact: true}).click();
    assert.equal((await stale).status(), 409);
    await connect(process.env.BOARD_TOKEN);
    const updated = page.getByRole("article").filter({hasText: "Updated before delete"});
    await updated.getByRole("button", {name: "Delete message", exact: true}).click();
    const removed = page.waitForResponse(response => response.url().endsWith(path));
    await updated.getByRole("button", {name: "Confirm delete", exact: true}).click();
    assert.equal((await removed).status(), 200);
    await page.locator("#messages").getByText("Message deleted.", {exact: true}).waitFor();
    await connect(process.env.BOARD_OBSERVER_TOKEN);
    await page.getByText("Deletion test thread", {exact: true}).last().waitFor();
    assert.equal(await page.getByRole("button", {name: "Delete message", exact: true}).count(), 0);
    const denied = await send(path, {delete: {messageId: threadId, ifRevision: "1"}}, process.env.BOARD_OBSERVER_TOKEN);
    assert.equal(denied.status, 403);
  } finally {
    await browser.close();
  }
}

verify().catch(error => { process.stderr.write(error.stack + "\n"); process.exitCode = 1; });
