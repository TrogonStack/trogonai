import assert from "node:assert/strict";
import { signIn, loadPlaywright } from "./session.mjs";

const { chromium } = await loadPlaywright();

async function verify() {
  const endpoint = process.env.BOARD_ENDPOINT;
  const board = process.env.BOARD_ID;
  const base = endpoint + "/v1alpha1/boards/" + board;
  const headers = {Authorization: "Bearer " + process.env.BOARD_TOKEN, "Content-Type": "application/json"};
  const rootResponse = await fetch(base + "/messages:write", {
    method: "POST", headers,
    body: JSON.stringify({post: {channel: "inspector-schedules", content: {markdown: "Schedule destination thread."}}}),
  });
  assert.equal(rootResponse.status, 200);
  const root = (await rootResponse.json()).threadId;
  const browser = await chromium.launch({headless: true, executablePath: process.env.BOARD_TEST_CHROMIUM});
  try {
    const page = await browser.newPage();
    page.setDefaultTimeout(6000);
    const open = async (target, token) => {
      await signIn(target, token);
      await target.goto(endpoint + "/board/inspect?" + new URLSearchParams({board, channel: "inspector-schedules", thread: root}));
      await target.getByRole("button", {name: "Connect", exact: true}).click();
      await target.getByRole("region", {name: "Thread", exact: true})
        .getByText("Schedule destination thread.", {exact: true}).waitFor();
      await target.locator("#workspace:not([aria-busy])").waitFor();
    };
    await open(page, process.env.BOARD_TOKEN);
    const at = await page.evaluate(() => {
      const date = new Date(Date.now() + 3_600_000);
      date.setSeconds(0, 0);
      const pad = value => String(value).padStart(2, "0");
      return {
        value: date.getFullYear() + "-" + pad(date.getMonth() + 1) + "-" + pad(date.getDate()) +
          "T" + pad(date.getHours()) + ":" + pad(date.getMinutes()),
        ms: date.getTime(),
      };
    });
    const post = page.locator("#post");
    const reply = page.locator("#reply");
    await post.getByLabel("Message", {exact: true}).fill("Scheduled root once.");
    await post.getByLabel("Post labels", {exact: true}).fill("kind=scheduled");
    await post.getByLabel("Post delivery", {exact: true}).selectOption("once");
    await post.getByLabel("Send at", {exact: true}).fill(at.value);
    const rootFile = {name: "scheduled-root.txt", mimeType: "text/plain", buffer: Buffer.from("Root attachment bytes.")};
    const replyFile = {name: "scheduled-reply.txt", mimeType: "text/plain", buffer: Buffer.from("Reply attachment bytes.")};
    await post.getByLabel("Attach files", {exact: true}).setInputFiles(rootFile);
    const attempts = [];
    const uploads = [];
    let loseAcknowledgement = true;
    await page.route("**/schedules/*", async route => {
      const request = route.request();
      if (request.method() !== "POST" || !/\/schedules\/sch_[^/:]+$/.test(new URL(request.url()).pathname)) {
        await route.continue();
        return;
      }
      attempts.push({path: new URL(request.url()).pathname, body: request.postDataJSON()});
      const response = await route.fetch();
      assert.equal(response.status(), 200);
      if (loseAcknowledgement) {
        loseAcknowledgement = false;
        await route.fulfill({status: 503, contentType: "application/json", body: JSON.stringify({message: "Simulated schedule acknowledgement loss."})});
      } else await route.fulfill({response});
    });
    const immediateWrites = [];
    page.on("request", request => {
      if (request.method() !== "POST") return;
      const path = new URL(request.url()).pathname;
      if (path.endsWith("/messages:write")) immediateWrites.push(request.url());
      if (path.endsWith("/attachments")) uploads.push(path);
    });
    const schedulePost = post.getByRole("button", {name: "Schedule message", exact: true});
    await schedulePost.click();
    const receipt = page.getByRole("status").filter({hasText: /Simulated schedule acknowledgement loss|Scheduled messages cannot include files/});
    await receipt.waitFor();
    assert.equal(await receipt.textContent(), "Simulated schedule acknowledgement loss.");
    assert.equal(await post.getByLabel("Message", {exact: true}).inputValue(), "Scheduled root once.");
    assert.equal(await post.getByLabel("Post labels", {exact: true}).inputValue(), "kind=scheduled");
    await post.getByRole("button", {name: "Remove " + rootFile.name, exact: true}).waitFor();
    await page.clock.setFixedTime(at.ms + 1);
    await schedulePost.click();
    const retry = page.getByRole("status").filter({hasText: /Message scheduled|Choose a future send time/});
    await retry.waitFor();
    assert.equal(await retry.textContent(), "Message scheduled.");
    await page.clock.setFixedTime(new Date());
    const schedules = page.getByRole("region", {name: "Scheduled messages", exact: true});
    await schedules.getByText("Scheduled root once.", {exact: true}).waitFor();
    await schedules.getByText(rootFile.name, {exact: true}).waitFor();
    assert.equal(attempts.length, 2);
    assert.deepEqual(attempts[0], attempts[1]);
    assert.equal(uploads.length, 1);
    assert.equal(attempts[0].body.spec.content.attachmentIds.length, 1);
    assert.equal(await post.getByRole("button", {name: "Remove " + rootFile.name, exact: true}).count(), 0);
    assert.equal(await post.getByLabel("Message", {exact: true}).inputValue(), "");
    assert.equal(await post.getByLabel("Post labels", {exact: true}).inputValue(), "");
    const onceResponse = await fetch(endpoint + attempts[0].path, {headers});
    assert.equal(onceResponse.status, 200);
    const once = await onceResponse.json();
    assert.equal(once.spec.channel, "inspector-schedules");
    assert.equal(Number(once.spec.firstAtMs), at.ms);
    assert.equal(once.spec.everyMs, undefined);
    assert.deepEqual(once.spec.labels, {kind: "scheduled"});
    assert.equal(once.spec.content.attachments[0].id, attempts[0].body.spec.content.attachmentIds[0]);
    assert.equal(once.spec.content.attachments[0].name, rootFile.name);
    await page.unroute("**/schedules/*");

    for (const [form, target, mode, text] of [
      [post, "root", "repeat", "Scheduled root recurring."],
      [reply, "reply", "once", "Scheduled reply once."],
      [reply, "reply", "repeat", "Scheduled reply recurring."],
    ]) {
      await form.getByLabel(target === "root" ? "Message" : "Reply", {exact: true}).fill(text);
      await form.getByLabel(target === "root" ? "Post delivery" : "Reply delivery", {exact: true}).selectOption(mode);
      await form.getByLabel("Send at", {exact: true}).fill(at.value);
      if (mode === "repeat") {
        await form.getByLabel("Repeat every (minutes)", {exact: true}).fill("60");
        await form.getByLabel("Total deliveries", {exact: true}).fill("3");
      }
      if (target === "reply" && mode === "repeat") {
        await form.getByLabel("Attach files", {exact: true}).setInputFiles(replyFile);
      }
      const creation = page.waitForResponse(response => response.request().method() === "POST" && /\/schedules\/sch_[^/:]+$/.test(new URL(response.url()).pathname));
      await form.getByRole("button", {name: target === "root" ? "Schedule message" : "Schedule reply", exact: true}).click();
      assert.equal((await creation).status(), 200);
      await schedules.getByText(text, {exact: true}).waitFor();
    }
    assert.deepEqual(immediateWrites, []);
    assert.equal(uploads.length, 2);
    const listResponse = await fetch(base + "/schedules?limit=100", {headers});
    assert.equal(listResponse.status, 200);
    const list = (await listResponse.json()).schedules;
    assert.equal(list.length, 4);
    for (const schedule of list) {
      assert.equal(schedule.state, "STATE_PENDING");
      assert.equal(Number(schedule.spec.firstAtMs), at.ms);
      const isReply = schedule.spec.content.markdown.includes("reply");
      assert.equal(schedule.spec.threadId, isReply ? root : undefined);
      assert.equal(schedule.spec.channel, isReply ? undefined : "inspector-schedules");
      if (schedule.spec.content.markdown.includes("recurring")) {
        assert.equal(Number(schedule.spec.everyMs), 3_600_000);
        assert.equal(schedule.spec.times, 3);
        if (isReply) assert.equal(schedule.spec.content.attachments[0].name, replyFile.name);
      }
    }
    const row = schedules.getByRole("article").filter({hasText: "Scheduled root once."});
    const cancellation = page.waitForResponse(response => response.url().endsWith("/schedules/" + once.id + ":cancel"));
    await row.getByRole("button", {name: "Cancel schedule", exact: true}).click();
    assert.equal((await cancellation).status(), 200);
    await row.getByText("Canceled", {exact: true}).waitFor();
    const canceledResponse = await fetch(base + "/schedules/" + once.id, {headers});
    assert.equal((await canceledResponse.json()).state, "STATE_CANCELED");
    await post.getByLabel("Create as task", {exact: true}).check();
    assert.equal(await post.getByLabel("Post delivery", {exact: true}).isVisible(), false);
    await page.close();

    const observer = await browser.newPage();
    observer.setDefaultTimeout(6000);
    await open(observer, process.env.BOARD_OBSERVER_TOKEN);
    const denied = observer.locator("#reply");
    await denied.getByLabel("Reply", {exact: true}).fill("A refused schedule keeps its draft.");
    await denied.getByLabel("Reply delivery", {exact: true}).selectOption("once");
    await denied.getByLabel("Send at", {exact: true}).fill(at.value);
    const rejection = observer.waitForResponse(response => response.request().method() === "POST" && /\/schedules\/sch_[^/:]+$/.test(new URL(response.url()).pathname));
    await denied.getByRole("button", {name: "Schedule reply", exact: true}).click();
    assert.equal((await rejection).status(), 403);
    await observer.locator("#workspace:not([aria-busy])").waitFor();
    assert.equal(await denied.getByLabel("Reply", {exact: true}).inputValue(), "A refused schedule keeps its draft.");
    assert.equal(await denied.getByLabel("Send at", {exact: true}).inputValue(), at.value);
    await observer.close();
  } finally {
    await browser.close();
  }
}

verify().catch(error => {
  let detail = error.stack || String(error);
  for (const key of ["BOARD_TOKEN", "BOARD_OBSERVER_TOKEN"]) {
    if (process.env[key]) detail = detail.replaceAll(process.env[key], "[credential]");
  }
  process.stderr.write(detail + "\n");
  process.exitCode = 1;
});
