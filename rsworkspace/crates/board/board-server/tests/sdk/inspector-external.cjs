const assert = require("node:assert/strict");
const {chromium} = require("playwright");

async function verify() {
  const endpoint = process.env.BOARD_ENDPOINT;
  const board = process.env.BOARD_ID;
  const mount = process.env.BOARD_VERCEL_MOUNT;
  assert.ok(mount, "fixture requires its same-board compatibility mount");
  assert.ok(process.env.BOARD_MACHINE_TOKEN, "fixture requires its verified connector workload");
  const base = endpoint + "/v1/boards/" + board;
  const ownerHeaders = {Authorization: "Bearer " + process.env.BOARD_TOKEN, "Content-Type": "application/json"};
  const machineHeaders = {Authorization: "Bearer " + process.env.BOARD_MACHINE_TOKEN, "Content-Type": "application/json"};
  const mutate = async action => {
    const response = await fetch(base + ":mutate", {method: "POST", headers: ownerHeaders, body: JSON.stringify(action)});
    assert.equal(response.status, 200);
  };
  const channel = "inspector-external";
  const key = "slack-inspector-test";
  const externalChannel = key + ":C0123ABC";
  const externalThread = externalChannel + ":1730000000.000001";
  await mutate({createChannel: channel});
  await mutate({grant: {id: "external-manager", pattern: channel, grantee: {person: "owner"}, permissions: ["PERMISSION_READ", "PERMISSION_POST", "PERMISSION_MANAGE"]}});
  await mutate({grant: {id: "external-connector", pattern: channel, grantee: {workload: "machine"}, permissions: ["PERMISSION_READ", "PERMISSION_POST"]}});
  await mutate({setConnectorSync: {channel, workloadId: "machine", key, enabled: true}});
  const registered = await fetch(mount + "/watchers", {
    method: "POST", headers: machineHeaders, body: JSON.stringify({watch: {}, sync: [{key, platform: "slack"}]}),
  });
  assert.equal(registered.status, 200, "receipts need the connector's sync registration");
  const imported = await fetch(mount + "/sync/imports", {
    method: "POST", headers: machineHeaders,
    body: JSON.stringify({
      op: "post", channel, from: key, id: "inspector-import-root", text: "Imported external thread.", noSync: false,
      source: {key, channel: externalChannel, thread: externalThread}, labels: {},
      author: {id: key + ":user:U0123ABC", handle: "ada", name: "Ada", avatar: null, isBot: false},
      origin: {channel: externalChannel, thread: externalThread, message: "1730000000.000001", subthread: null, context: null},
    }),
  });
  assert.equal(imported.status, 200);
  const root = (await imported.json()).message;
  const localReply = async markdown => {
    const response = await fetch(base + "/threads/" + root + "/messages:write", {
      method: "POST", headers: ownerHeaders, body: JSON.stringify({reply: {content: {markdown}}}),
    });
    assert.equal(response.status, 200);
    return (await response.json()).messageId;
  };
  const delivered = await localReply("A recorded Slack delivery.");
  const unrecorded = await localReply("A reply with no delivery receipt.");
  const receipt = await fetch(mount + "/sync/receipts", {
    method: "POST", headers: machineHeaders,
    body: JSON.stringify({kind: "message", message: delivered, target: externalThread,
      external: {thread: externalThread, message: "1730000000.000002"}}),
  });
  assert.equal(receipt.status, 200);
  const externalPath = base + "/threads/" + root + "/external";
  const projection = await fetch(externalPath, {headers: ownerHeaders});
  assert.equal(projection.status, 200, "native Read must expose existing same-board external records");
  assert.equal(projection.headers.get("cache-control"), "private, no-store");
  const metadata = await projection.json();
  const rootUrl = "https://app.slack.com/archives/C0123ABC/p1730000000000001";
  const copyUrl = "https://app.slack.com/archives/C0123ABC/p1730000000000002";
  assert.equal(metadata.threadId, root);
  assert.equal(metadata.origin.url, rootUrl);
  assert.equal(metadata.messages.find(message => message.id === delivered).copyUrl, copyUrl);
  assert.equal(metadata.messages.find(message => message.id === unrecorded).copyUrl, undefined);
  const anonymous = await fetch(externalPath);
  assert.equal(anonymous.status, 401);

  const browser = await chromium.launch({headless: true, executablePath: process.env.BOARD_TEST_CHROMIUM});
  try {
    const page = await browser.newPage();
    page.setDefaultTimeout(6000);
    await page.goto(endpoint + "/board/inspect?" + new URLSearchParams({board, channel, thread: root}));
    await page.getByLabel("Access token", {exact: true}).fill(process.env.BOARD_TOKEN);
    await page.getByRole("button", {name: "Connect", exact: true}).click();
    const thread = page.getByRole("region", {name: "Thread", exact: true});
    await thread.getByText("Imported external thread.", {exact: true}).waitFor();
    const external = thread.getByRole("region", {name: "External delivery", exact: true});
    const link = external.getByRole("link", {name: "Open Slack thread", exact: true});
    await link.waitFor();
    assert.equal(await link.getAttribute("href"), rootUrl);
    assert.equal(await link.getAttribute("target"), "_blank");
    assert.ok((await link.getAttribute("rel")).includes("noopener"));
    const importedRow = thread.getByRole("article").filter({hasText: "Imported external thread."});
    await importedRow.getByText("Imported from Slack", {exact: true}).waitFor();
    const deliveredRow = thread.getByRole("article").filter({hasText: "A recorded Slack delivery."});
    await deliveredRow.getByText("Delivered", {exact: true}).waitFor();
    assert.equal(await deliveredRow.getByRole("link", {name: "View in Slack", exact: true}).getAttribute("href"), copyUrl);
    const unrecordedRow = thread.getByRole("article").filter({hasText: "A reply with no delivery receipt."});
    await unrecordedRow.getByText("No delivery recorded", {exact: true}).waitFor();
    assert.equal(await unrecordedRow.getByText("Pending", {exact: true}).count(), 0);
    assert.equal(await unrecordedRow.getByText("Failed", {exact: true}).count(), 0);
    const lateReceipt = await fetch(mount + "/sync/receipts", {
      method: "POST", headers: machineHeaders,
      body: JSON.stringify({kind: "message", message: unrecorded, target: externalThread,
        external: {thread: externalThread, message: "1730000000.000003"}}),
    });
    assert.equal(lateReceipt.status, 200);
    await external.getByRole("button", {name: "Refresh external delivery", exact: true}).click();
    await unrecordedRow.getByText("Delivered", {exact: true}).waitFor();
    assert.equal(await unrecordedRow.getByRole("link", {name: "View in Slack", exact: true}).getAttribute("href"),
      "https://app.slack.com/archives/C0123ABC/p1730000000000003");
    await page.route("**/threads/" + root + "/external", route => route.fulfill({
      status: 503, contentType: "application/json", body: JSON.stringify({message: "External records unavailable."}),
    }));
    await page.reload();
    await page.getByLabel("Access token", {exact: true}).fill(process.env.BOARD_TOKEN);
    await page.getByRole("button", {name: "Connect", exact: true}).click();
    await thread.getByText("A recorded Slack delivery.", {exact: true}).waitFor();
    await external.getByText("External delivery unavailable.", {exact: true}).waitFor();
    assert.equal(await external.getByRole("link").count(), 0);
    await page.close();
  } finally {
    await browser.close();
  }
  await mutate({grant: {id: "external-observer-no-read", pattern: channel,
    grantee: {person: "observer"}, permissions: ["PERMISSION_REACT"]}});
  const denied = await fetch(externalPath, {headers: {Authorization: "Bearer " + process.env.BOARD_OBSERVER_TOKEN}});
  assert.equal(denied.status, 403);
}

verify().catch(error => {
  let detail = error.stack || String(error);
  for (const key of ["BOARD_TOKEN", "BOARD_MACHINE_TOKEN", "BOARD_OBSERVER_TOKEN"]) {
    if (process.env[key]) detail = detail.replaceAll(process.env[key], "[credential]");
  }
  process.stderr.write(detail + "\n");
  process.exitCode = 1;
});
