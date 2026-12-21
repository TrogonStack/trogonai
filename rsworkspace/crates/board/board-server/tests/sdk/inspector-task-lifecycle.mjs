import assert from "node:assert/strict";
import { verifyTerminal } from "./inspector-terminal.mjs";
import { signIn, loadPlaywright } from "./session.mjs";

const { chromium } = await loadPlaywright();

async function verify() {
  const endpoint = process.env.BOARD_ENDPOINT;
  const board = process.env.BOARD_ID;
  const base = endpoint + "/v1alpha1/boards/" + board;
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

  async function requestRaw(path, data, token = ownerToken) {
    return fetch(base + path, {
      method: "POST",
      headers: {Authorization: "Bearer " + token, "Content-Type": "application/json"},
      body: JSON.stringify(data),
    });
  }

  for (const person of ["owner", "observer"]) {
    await request(":mutate", {grant: {
      id: "inspector-lifecycle-" + person,
      pattern: "task-lifecycle",
      grantee: {person},
      permissions: ["PERMISSION_READ", "PERMISSION_POST", ...(person === "owner" ? ["PERMISSION_MANAGE"] : [])],
    }});
  }
  const created = await request("/tasks:change", {
    create: {post: {channel: "task-lifecycle", content: {markdown: "Inspector lifecycle fixture."}}},
  });
  const path = "/threads/" + created.threadId;
  const mutation = "/tasks/" + created.taskId + ":change";
  const destination = endpoint + "/board/inspect?" + new URLSearchParams({board, view: "tasks", thread: created.threadId});
  const browser = await chromium.launch({headless: true, executablePath: process.env.BOARD_TEST_CHROMIUM});

  async function open(token, inboxPreview, messageId) {
    const page = await browser.newPage();
    page.setDefaultTimeout(6000);
    await signIn(page, token);
    if (inboxPreview) {
      await page.goto(endpoint + "/board?" + new URLSearchParams({board}));
      await page.getByRole("button", {name: "Connect", exact: true}).click();
      await page.getByRole("button", {name: "Inbox", exact: true}).click();
      const inbox = page.getByRole("dialog", {name: "Inbox", exact: true});
      await inbox.getByText(inboxPreview, {exact: true}).waitFor();
      await inbox.getByRole("button", {name: "Open Inspector lifecycle fixture.", exact: true}).click();
      const target = new URL(destination);
      if (messageId) target.searchParams.set("message", messageId);
      await page.waitForURL(target.href);
    } else {
      await page.goto(destination);
    }
    await page.getByRole("button", {name: "Connect", exact: true}).click();
    await state(page, inboxPreview ? "Claimed" : "Ready");
    await idle(page);
    return page;
  }

  const idle = page => page.locator("#workspace:not([aria-busy])").waitFor();
  const state = (page, name) => page.locator("#task-metadata").getByText(name, {exact: true}).waitFor();
  const button = (page, name) => page.getByRole("region", {name: "Task details", exact: true})
    .getByRole("button", {name, exact: true});

  async function change(page, name, kind, nextState) {
    await idle(page);
    const [response] = await Promise.all([
      page.waitForResponse(response => response.url() === base + mutation && response.request().method() === "POST"),
      button(page, name).click(),
    ]);
    assert.equal(response.status(), 200, kind);
    const action = response.request().postDataJSON()[kind];
    assert.ok(action, "native " + kind + " payload");
    await state(page, nextState);
    await idle(page);
    return action;
  }

  let phase = "ready access";
  try {
    const owner = await open(ownerToken);
    const observer = await open(observerToken);
    const sameActor = await open(ownerToken);
    await button(owner, "Cancel task").waitFor();
    await button(observer, "Block task").waitFor();
    assert.equal(await button(observer, "Cancel task").isVisible(), false);
    assert.equal(await button(owner, "Complete task").isVisible(), false);

    phase = "tab-local lease controls";
    await button(owner, "Claim task").click();
    await owner.getByText("Claimed in this tab.", {exact: true}).waitFor();
    const firstLease = (await request(path)).task.lease;
    await sameActor.getByText("Claimed in another tab.", {exact: true}).waitFor();
    await observer.getByText("Claimed by owner.", {exact: true}).waitFor();
    await button(owner, "Complete task").waitFor();
    await button(owner, "Fail task").waitFor();
    for (const page of [sameActor, observer]) {
      for (const label of ["Complete task", "Fail task", "Block task"]) {
        assert.equal(await button(page, label).isVisible(), false, label);
      }
    }

    phase = "complete and reopen";
    assert.equal((await change(owner, "Complete task", "complete", "Completed")).epoch, firstLease.epoch);
    await state(observer, "Completed");
    assert.equal(await button(observer, "Reopen task").isVisible(), false);
    await change(owner, "Reopen task", "reopen", "Ready");

    phase = "unleased block and unblock";
    await state(observer, "Ready");
    await idle(observer);
    await button(observer, "Block task").click();
    await observer.getByLabel("Blocking reason", {exact: true}).fill("Waiting for the review.");
    assert.deepEqual(await change(observer, "Block task", "block", "Blocked"), {reason: "Waiting for the review."});
    await owner.locator("#task-metadata").getByText("Waiting for the review.", {exact: true}).waitFor();
    await change(observer, "Unblock task", "unblock", "Ready");

    phase = "leased failure and acknowledgement retry";
    await state(owner, "Ready");
    await idle(owner);
    await button(owner, "Claim task").click();
    await owner.getByText("Claimed in this tab.", {exact: true}).waitFor();
    await idle(owner);
    const secondLease = (await request(path)).task.lease;
    assert.ok(BigInt(secondLease.epoch) > BigInt(firstLease.epoch));
    await sameActor.clock.install();
    await request(mutation, {recordSession: {epoch: secondLease.epoch, session: "session-inspector-fixture"}});
    await owner.locator("#task-metadata").getByText("Recorded agent session", {exact: true}).waitFor();
    await owner.locator("#task-metadata").getByText("session-inspector-fixture", {exact: true}).waitFor();
    await state(owner, "Recorded session only");
    const terminal = "https://runner.example.com/terminals/fixture";
    const result = "https://runner.example.com/results/fixture";
    const recordRun = refs => request(mutation, {recordLiveRun: {
      epoch: secondLease.epoch,
      session: "session-inspector-fixture",
      liveRun: {
        checkout: "/workspace/checkout",
        machine: "runner-a",
        agent: "acp-agent",
        liveness: "running",
        ...refs,
      },
    }});
    const metadata = owner.locator("#task-metadata");
    await recordRun({terminal: "term-1", diff: "data:text/plain,fixture", result: "http://runner.example.com/results/fixture"});
    await state(owner, "term-1");
    await state(owner, "data:text/plain,fixture");
    assert.equal(await metadata.getByRole("link").count(), 0);
    await recordRun({terminal, diff: "src/task.rs", result});
    for (const value of ["/workspace/checkout", "runner-a", "acp-agent", "running", "src/task.rs"]) {
      await state(owner, value);
    }
    for (const url of [terminal, result]) {
      const link = metadata.getByRole("link", {name: url, exact: true});
      assert.equal(await link.getAttribute("href"), url);
      assert.equal(await link.getAttribute("rel"), "noopener noreferrer");
    }
    assert.equal(await metadata.getByRole("link").count(), 2);

    phase = "sandbox terminal detach, resume and task invalidation";
    await verifyTerminal(owner, recordRun);

    phase = "supervised permission approval and stale response";
    await request(":mutate", {grant: {
      id: "inspector-reviewer",
      pattern: "task-lifecycle",
      grantee: {person: "observer"},
      permissions: ["PERMISSION_READ", "PERMISSION_POST", "PERMISSION_MANAGE"],
    }});
    await request(mutation, {requestPermission: {
      requestId: "first",
      expiresAtMs: String(Date.now() + 30000),
      epoch: secondLease.epoch,
      session: "session-inspector-fixture",
      toolCall: "call-inspector-fixture",
      operation: "Edit <guide> in /workspace/guide.md",
      options: [
        {optionId: "allow-once", label: "Continue", kind: "allow_once"},
        {optionId: "allow-always", label: "Continue", kind: "allow_always"},
        {optionId: "reject-once", label: "Decline", kind: "reject_once"},
        {optionId: "reject-always", label: "Decline", kind: "reject_always"},
        {optionId: "other", label: "Continue"},
      ],
    }});
    const pendingInbox = await request("/inbox", undefined, observerToken);
    assert.equal(pendingInbox.unreadCount, "1");
    assert.equal(pendingInbox.items[0].reasons[0].kind, "review_request");
    assert.match(pendingInbox.items[0].reasons[0].sourceId, /^permission:/);
    await observer.getByRole("region", {name: "Pending agent permission", exact: true}).waitFor();
    assert.match(await observer.locator("#task-permission-operation").textContent(), /Edit <guide> in \/workspace\/guide.md/);
    const verified = page => page.getByRole("checkbox", {name: /I independently verified/});
    const allowOnce = "Allow once · Continue";
    const gated = [allowOnce, "Allow always · Continue", "Unknown scope · Continue"];
    assert.equal(await observer.locator("#task-permission-options button").first().isDisabled(), true,
      "an agent summary alone cannot enable approval");
    for (const choice of gated) assert.equal(await button(observer, choice).isDisabled(), true, choice);
    for (const choice of ["Reject once · Decline", "Reject always · Decline", "Cancel request"]) {
      assert.equal(await button(observer, choice).isEnabled(), true, choice);
    }
    await verified(observer).check();
    for (const choice of gated) assert.equal(await button(observer, choice).isEnabled(), true, choice);
    await verified(observer).uncheck();
    assert.equal(await button(observer, allowOnce).isDisabled(), true);
    await verified(observer).check();
    await state(sameActor, "Waiting for permission");
    await verified(sameActor).check();
    await sameActor.clock.fastForward(32_000);
    await state(sameActor, "running");
    assert.equal(await button(sameActor, allowOnce).isVisible(), false);
    await sameActor.clock.fastForward(33_000);
    await state(sameActor, "Recorded session only");
    assert.equal(await button(sameActor, allowOnce).isVisible(), false);
    assert.equal(await sameActor.locator("#task-metadata a").count(), 0);
    const answers = [];
    await observer.route("**" + mutation, async route => {
      answers.push(route.request().postDataJSON());
      if (answers.length === 1) {
        await route.fulfill({status: 503, json: {message: "Permission delivery interrupted."}});
      } else {
        await route.continue();
      }
    });
    await button(observer, allowOnce).click();
    await observer.getByRole("status").filter({hasText: "Permission delivery interrupted."}).waitFor();
    await idle(observer);
    await button(observer, allowOnce).click();
    await observer.getByRole("status").filter({hasText: "Decision recorded by Board. Delivery to the agent is unconfirmed."}).waitFor();
    assert.equal(answers.length, 2);
    assert.ok(answers[0].idempotencyKey);
    assert.deepEqual(answers[0], answers[1]);
    assert.equal(answers[0].answerPermission.requestId, "first");
    assert.equal(answers[0].answerPermission.optionId, "allow-once");
    await state(owner, "Allow once · Continue for call-inspector-fixture");
    const answeredInbox = await request("/inbox", undefined, observerToken);
    assert.equal(answeredInbox.unreadCount ?? "0", "0");
    async function assertLateAnswerRejected(requestId, optionId) {
      const response = await requestRaw(mutation, {answerPermission: {
        requestId,
        epoch: secondLease.epoch,
        session: "session-inspector-fixture",
        toolCall: "call-inspector-fixture",
        optionId,
      }}, observerToken);
      assert.equal(response.status, 400);
      assert.equal((await response.json()).code, "failed_precondition");
    }
    await assertLateAnswerRejected("first", "reject-once");

    await request(mutation, {clearPermission: {
      requestId: "first",
      epoch: secondLease.epoch,
      session: "session-inspector-fixture",
      toolCall: "call-inspector-fixture",
    }});

    phase = "permission cancellation survives inspector reconnect";
    await request(mutation, {requestPermission: {
      requestId: "second",
      expiresAtMs: String(Date.now() + 30000),
      epoch: secondLease.epoch,
      session: "session-inspector-fixture",
      toolCall: "call-inspector-fixture",
      options: [{optionId: "allow-once", label: "Allow once", kind: "allow_once"}],
    }});
    await observer.getByText(/Operation details unavailable/).waitFor();
    assert.equal(await verified(observer).isChecked(), false);
    assert.equal(await observer.locator("#task-permission-options button").first().isDisabled(), true);
    await observer.close();
    const reconnectedObserver = await open(observerToken, "Agent permission request: Allow once");
    await reconnectedObserver.getByText(/Operation details unavailable/).waitFor();
    await reconnectedObserver.getByRole("region", {name: "Pending agent permission", exact: true}).waitFor();
    assert.equal(await verified(reconnectedObserver).isChecked(), false);
    assert.equal(await reconnectedObserver.locator("#task-permission-options button").first().isDisabled(), true);
    await assertLateAnswerRejected("first", "allow-once");
    await reconnectedObserver.getByRole("button", {name: "Cancel request", exact: true}).click();
    await reconnectedObserver.getByRole("status").filter({hasText: "Cancellation recorded by Board."}).waitFor();
    await state(owner, "Canceled for call-inspector-fixture");
    await assertLateAnswerRejected("second", "allow-once");
    const canceledInbox = await request("/inbox", undefined, observerToken);
    assert.equal(canceledInbox.unreadCount ?? "0", "0");
    const afterCancel = await request(path);
    assert.equal(afterCancel.task.permission.responseCancelled, true);

    await request(":mutate", {revokeGrantId: "inspector-reviewer"});
    phase = "native task mention after permission settlement";
    const mention = "@observer please check this task";
    const reply = await request(path + "/messages:write", {reply: {content: {markdown: mention}}});
    const mentioned = await open(observerToken, mention, reply.messageId);
    assert.equal(new URL(mentioned.url()).searchParams.get("message"), reply.messageId);
    await mentioned.close();
    await button(owner, "Fail task").click();
    await owner.getByLabel("Failure reason", {exact: true}).fill("The fixture check failed.");
    const attempts = [];
    await owner.route("**" + mutation, async route => {
      attempts.push(route.request().postDataJSON());
      const response = await route.fetch();
      assert.equal(response.status(), 200);
      if (attempts.length === 1) {
        await route.fulfill({status: 503, contentType: "application/json", body: JSON.stringify({message: "Simulated lost failure acknowledgement."})});
      } else {
        await route.fulfill({response});
      }
    });
    await button(owner, "Fail task").click();
    await owner.getByRole("status").filter({hasText: "Simulated lost failure acknowledgement."}).waitFor();
    await state(owner, "Failed");
    assert.equal(await metadata.getByRole("link").count(), 0);
    await state(owner, "Recorded session only");
    assert.equal(await metadata.getByText("Permission", {exact: true}).count(), 0);
    assert.equal(await button(owner, "Reopen task").isVisible(), false);
    assert.equal(await owner.getByLabel("Failure reason", {exact: true}).inputValue(), "The fixture check failed.");
    await change(owner, "Retry failure", "fail", "Failed");
    assert.equal(attempts.length, 2);
    assert.deepEqual(attempts[0], attempts[1]);
    assert.deepEqual(attempts[0].fail, {epoch: secondLease.epoch, reason: "The fixture check failed."});
    await owner.unroute("**" + mutation);
    await change(owner, "Reopen task", "reopen", "Ready");

    phase = "confirmed cancellation";
    await button(owner, "Cancel task").click();
    assert.equal((await request(path)).task.state, "ready");
    await change(owner, "Confirm cancellation", "cancel", "Canceled");
    await state(reconnectedObserver, "Canceled");
    assert.equal((await request(path)).task.state, "canceled");
    assert.equal(await button(reconnectedObserver, "Reopen task").isVisible(), false);
    await reconnectedObserver.close();
  } catch (error) {
    error.message = "Inspector task lifecycle (" + phase + "): " + error.message;
    throw error;
  } finally {
    await browser.close();
  }
}

verify().catch(error => {
  const message = [process.env.BOARD_TOKEN, process.env.BOARD_OBSERVER_TOKEN]
    .filter(Boolean).reduce((message, token) => message.replaceAll(token, "[credential]"), error.message);
  process.stderr.write(message + "\n");
  process.exitCode = 1;
});
