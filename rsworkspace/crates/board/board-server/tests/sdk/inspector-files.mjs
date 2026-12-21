import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { sessionId, sessionTag, signIn, loadPlaywright } from "./session.mjs";

const { chromium } = await loadPlaywright();

async function connect(page, endpoint, board, token, address = "/board/inspect") {
  await signIn(page, token);
  await page.goto(new URL(address, endpoint).href);
  await page.getByLabel("Board ID").fill(board);
  await page.getByRole("button", {name: "Connect", exact: true}).click();
  await page.getByRole("heading", {name: "Studio", exact: true}).waitFor();
  await page.locator("#workspace:not([aria-busy])").waitFor();
}

async function verify() {
  const {BOARD_ENDPOINT: endpoint, BOARD_ID: board, BOARD_TOKEN: token, BOARD_OBSERVER_TOKEN: observer} = process.env;
  const browser = await chromium.launch({executablePath: process.env.BOARD_TEST_CHROMIUM, headless: true});
  try {
    const owner = await browser.newPage({acceptDownloads: true});
    owner.setDefaultTimeout(6000);
    await connect(owner, endpoint, board, token);
    const picker = owner.locator("#post").getByLabel("Attach files", {exact: true});
    assert.equal(await picker.count(), 1, "the message composer has an accessible file picker");
    await owner.getByLabel("Channel", {exact: true}).fill("media");
    await owner.getByLabel("Message", {exact: true}).fill("Release evidence");
    const png = await owner.evaluate(() => {
      const canvas = document.createElement("canvas");
      canvas.width = canvas.height = 1;
      canvas.getContext("2d").fillRect(0, 0, 1, 1);
      return canvas.toDataURL().split(",")[1];
    });
    const webm = await owner.evaluate(async () => {
      const canvas = document.createElement("canvas");
      canvas.width = canvas.height = 16;
      const context = canvas.getContext("2d");
      const stream = canvas.captureStream(20);
      const recorder = new MediaRecorder(stream, {mimeType: "video/webm;codecs=vp8"});
      const chunks = [];
      recorder.addEventListener("dataavailable", event => chunks.push(event.data));
      const stopped = new Promise(resolve => recorder.addEventListener("stop", resolve, {once: true}));
      recorder.start();
      context.fillRect(0, 0, 16, 16);
      await new Promise(resolve => setTimeout(resolve, 120));
      context.clearRect(0, 0, 16, 16);
      await new Promise(resolve => setTimeout(resolve, 120));
      recorder.stop();
      await stopped;
      for (const track of stream.getTracks()) track.stop();
      return Array.from(new Uint8Array(await new Blob(chunks).arrayBuffer()));
    });
    await picker.setInputFiles([
      {name: "evidence.png", mimeType: "image/png", buffer: Buffer.from(png, "base64")},
      {name: "evidence.webm", mimeType: "video/webm", buffer: Buffer.from(webm)},
      {name: "release.txt", mimeType: "text/plain", buffer: Buffer.from("green release\n")},
      {name: "unsafe.html", mimeType: "text/html", buffer: Buffer.from("<p>Download-only attachment</p>")},
    ]);
    await owner.locator("#post").getByText("release.txt", {exact: true}).waitFor();
    let uploads = 0;
    owner.on("request", request => {
      if (request.method() === "POST" && new URL(request.url()).pathname.endsWith("/attachments")) uploads++;
    });
    const messageRoute = "**/messages:write";
    await owner.route(messageRoute, async route => {
      const committed = await route.fetch();
      if (!committed.ok()) return route.fulfill({response: committed});
      await route.fulfill({status: 503, json: {message: "Fixture lost the write receipt."}});
    }, {times: 1});
    const postMessage = owner.getByRole("button", {name: "Post message", exact: true});
    await postMessage.click();
    await owner.getByText("Fixture lost the write receipt.", {exact: true}).waitFor();
    await owner.locator("#post").getByText("release.txt", {exact: true}).waitFor();
    assert.equal(uploads, 4);
    await postMessage.click();
    const article = owner.locator("#messages > article.message").filter({hasText: "Release evidence"});
    await article.getByRole("img", {name: "evidence.png", exact: true}).waitFor();
    const image = article.getByRole("img", {name: "evidence.png", exact: true});
    assert.match(await image.getAttribute("src"), /^blob:/);
    await owner.waitForFunction(() => document.querySelector('img[alt="evidence.png"]')?.naturalWidth === 1);
    const video = article.locator("video[controls]");
    await video.waitFor();
    assert.match(await video.getAttribute("src"), /^blob:/);
    await owner.waitForFunction(() => document.querySelector("#messages video")?.videoWidth === 16);
    await article.getByRole("button", {name: "Download unsafe.html", exact: true}).waitFor();
    assert.equal(await article.locator("img, video, iframe, object, embed").count(), 2);
    assert.equal(await owner.locator("#messages > article.message").count(), 1);
    const threadList = await fetch(new URL("/v1alpha1/boards/" + board + "/threads?channel=media", endpoint), {
      headers: {Authorization: "Bearer " + token},
    });
    assert.equal(threadList.status, 200);
    assert.equal((await threadList.json()).threads.length, 1, "lost receipt retry recovers the original thread");
    assert.equal(uploads, 4, "retrying reuses successfully uploaded IDs");
    assert.equal(await owner.locator("#post").getByText("release.txt", {exact: true}).count(), 0);

    await owner.locator("#workspace:not([aria-busy])").waitFor();
    await article.getByRole("button", {name: "Edit message", exact: true}).click();
    await article.getByRole("textbox", {name: "Edit message", exact: true}).fill("Updated release evidence");
    await article.getByRole("button", {name: "Save changes", exact: true}).click();
    await owner.getByText("Message updated.", {exact: true}).waitFor();
    await owner.getByText("Updated release evidence", {exact: true}).last().waitFor();
    await owner.locator("#messages > article.message").getByRole("img", {name: "evidence.png", exact: true}).waitFor();

    await owner.locator("#workspace:not([aria-busy])").waitFor();
    const reply = owner.getByLabel("Reply", {exact: true});
    await reply.evaluate(input => {
      const clipboardData = new DataTransfer();
      clipboardData.items.add(new File(["pasted footage notes"], "pasted.txt", {type: "text/plain"}));
      input.dispatchEvent(new ClipboardEvent("paste", {clipboardData, bubbles: true, cancelable: true}));
    });
    await owner.locator("#reply").getByText("pasted.txt", {exact: true}).waitFor();
    await owner.getByRole("button", {name: "Send reply", exact: true}).click();
    await owner.locator("#messages > article.message").getByRole("button", {name: "Download pasted.txt", exact: true}).waitFor();

    const reader = await browser.newPage({acceptDownloads: true});
    reader.setDefaultTimeout(6000);
    await connect(reader, endpoint, board, observer, owner.url());
    await reader.locator("#messages > article.message").getByText("Updated release evidence", {exact: true}).waitFor();
    await reader.getByRole("img", {name: "evidence.png", exact: true}).waitFor();
    const fileRequest = reader.waitForResponse(response => {
      const path = new URL(response.url()).pathname;
      return path.includes("/attachments/") && response.request().method() === "GET" && response.status() === 200 &&
        response.headers()["content-disposition"]?.includes("release.txt");
    });
    const downloading = reader.waitForEvent("download");
    await reader.getByRole("button", {name: "Download release.txt", exact: true}).click();
    const [download, fetched] = await Promise.all([downloading, fileRequest]);
    assert.equal(download.suggestedFilename(), "release.txt");
    assert.equal(await readFile(await download.path(), "utf8"), "green release\n");
    const sent = await fetched.request().allHeaders();
    assert.equal(sent.authorization, undefined, "a signed-in page never holds a bearer credential");
    assert.equal(sent["board-session"], sessionTag(observer), "attachment GET names the connected reader's session");
    assert.ok(sent.cookie.includes("__Host-board_session=" + sessionId(observer)), "attachment GET authenticates as the connected reader");
    assert.ok(!new URL(fetched.url()).search, "attachment URL contains no credentials");
    const anonymous = await fetch(fetched.url());
    assert.ok([401, 403, 404].includes(anonymous.status), "an anonymous download cannot read attachment bytes");
    const privateChannel = await fetch(new URL("/v1alpha1/boards/" + board + ":mutate", endpoint), {
      method: "POST",
      headers: {Authorization: "Bearer " + token, "Content-Type": "application/json"},
      body: JSON.stringify({grant: {
        id: "media-private", pattern: "media", grantee: {person: "owner"}, permissions: ["PERMISSION_READ"],
      }}),
    });
    assert.equal(privateChannel.status, 200);
    const denied = await fetch(fetched.url(), {headers: {Authorization: "Bearer " + observer}});
    assert.equal(denied.status, 404, "attachment downloads use current channel access");
  } finally {
    await browser.close();
  }
}

verify().catch(error => {
  process.stderr.write(error.stack + "\n");
  process.exitCode = 1;
});
