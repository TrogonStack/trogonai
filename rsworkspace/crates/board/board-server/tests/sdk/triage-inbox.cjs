const assert = require("node:assert/strict");
const {signIn} = require("./session.cjs");

module.exports = async function verifyTriageInbox(page) {
  const endpoint = process.env.BOARD_ENDPOINT;
  const suiteBoard = process.env.BOARD_ID;
  const board = suiteBoard.slice(0, -1) + (suiteBoard.endsWith("c") ? "d" : "c");
  const base = endpoint + "/v1/boards/" + board;
  const owner = {authorization: "Bearer " + process.env.BOARD_TOKEN, "content-type": "application/json"};
  const reviewer = {authorization: "Bearer " + process.env.BOARD_TEST_READER, "content-type": "application/json"};
  const api = async (path, method = "GET", body, headers = owner) => {
    const response = await page.request.fetch(base + path, {method, headers, data: body});
    const text = await response.text();
    assert.ok(response.ok(), method + " " + path + " returned " + response.status() + " " + text);
    return text ? JSON.parse(text) : null;
  };

  await api(":mutate", "POST", {createName: "Triage inbox browser"});
  await api(":mutate", "POST", {grant: {
    id: "triage-inbox-reviewer",
    pattern: "triage-private",
    grantee: {person: "observer"},
    permissions: ["PERMISSION_READ", "PERMISSION_LABEL"],
  }});
  await api(":mutate", "POST", {grant: {
    id: "triage-inbox-owner",
    pattern: "triage-private",
    grantee: {person: "owner"},
    permissions: ["PERMISSION_READ", "PERMISSION_POST", "PERMISSION_LABEL", "PERMISSION_MANAGE"],
  }});
  await api("/issue-forms/triage-inbox-e2e", "PUT", {form: {
    name: "Triage inbox",
    channel: "triage-private",
    defaultTitle: "Private inbox report",
    labels: ["Billing"],
    elements: [],
    triage: {
      enabled: true,
      rules: [{id: "billing", label: "Billing", reviewer: "observer"}],
    },
  }});
  const submit = () => api("/issue-forms/triage-inbox-e2e:submit", "POST", {
    formRevision: 1,
    title: "Private inbox report",
    answers: {},
    idempotencyKey: "triage-inbox-submission",
  });
  const first = await submit();
  const replay = await submit();
  assert.equal(first.id, replay.id);
  assert.equal(first.triageEntry.id, replay.triageEntry.id);

  const second = await page.context().browser().newPage();
  try {
    await second.goto(endpoint + "/board");
    await second.getByLabel("Board ID", {exact: true}).fill(board);
    await signIn(second, process.env.BOARD_TEST_READER);
    await second.getByRole("button", {name: "Connect", exact: true}).click();
    await second.getByRole("heading", {name: "Issues", exact: true}).waitFor();
    await second.getByRole("button", {name: "Inbox", exact: true}).click();
    const panel = second.getByRole("dialog", {name: "Inbox", exact: true});
    await panel.waitFor();
    const row = panel.locator(".inbox-item").filter({hasText: "Private inbox report"});
    await row.waitFor();
    assert.match(await row.textContent(), /Review requested/);
    assert.match(await panel.locator("#inboxSummary").textContent(), /1 unread item/);

    await row.getByRole("button", {name: "Mark read", exact: true}).click();
    await panel.getByText("No unread attention.", {exact: true}).waitFor();

    const reassigned = await api("/triage/" + encodeURIComponent(first.triageEntry.id) + ":reassign", "POST", {
      ifRevision: first.triageEntry.revision,
      reviewer: "owner",
    });
    assert.equal(reassigned.reviewer, "owner");
    await panel.getByRole("button", {name: "Refresh", exact: true}).click();
    await panel.getByText("No unread attention.", {exact: true}).waitFor();

    const returned = await api("/triage/" + encodeURIComponent(first.triageEntry.id) + ":reassign", "POST", {
      ifRevision: reassigned.revision,
      reviewer: "observer",
    });
    assert.equal(returned.reviewer, "observer");
    await panel.getByRole("button", {name: "Refresh", exact: true}).click();
    await row.waitFor();
    assert.match(await panel.locator("#inboxSummary").textContent(), /1 unread item/);

    await row.getByRole("button", {name: "Snooze 1 hour", exact: true}).click();
    await panel.getByText("No unread attention.", {exact: true}).waitFor();
    let entries = await api("/triage?view=all");
    let entry = entries.entries.find(candidate => candidate.id === first.triageEntry.id);
    assert.equal(entry.state, "pending");

    const sharedUntil = Date.now() + 2000;
    const snoozed = await api("/triage/" + encodeURIComponent(entry.id) + ":snooze", "POST", {
      ifRevision: entry.revision,
      untilMs: sharedUntil,
    });
    assert.equal(snoozed.state, "snoozed");
    await new Promise(resolve => setTimeout(resolve, 2500));
    await panel.getByRole("button", {name: "Refresh", exact: true}).click();
    await panel.getByText("No unread attention.", {exact: true}).waitFor();
    await api("/inbox:snooze", "POST", {issueId: first.id, untilMs: 0}, reviewer);
    await panel.getByRole("button", {name: "Refresh", exact: true}).click();
    await row.waitFor();

    entries = await api("/triage?view=all");
    entry = entries.entries.find(candidate => candidate.id === first.triageEntry.id);
    const accepted = await api("/triage/" + encodeURIComponent(entry.id) + ":accept", "POST", {
      ifRevision: entry.revision,
      classification: "Bug",
      assignee: "owner",
      idempotencyKey: "triage-inbox-accept",
    }, reviewer);
    assert.equal(accepted.applied, true);
    await panel.getByRole("button", {name: "Refresh", exact: true}).click();
    await panel.getByText("No unread attention.", {exact: true}).waitFor();

    await api(":mutate", "POST", {revokeGrantId: "triage-inbox-reviewer"});
    await panel.getByRole("button", {name: "Refresh", exact: true}).click();
    await panel.getByText("No unread attention.", {exact: true}).waitFor();
    assert.equal(await panel.getByText("Private inbox report", {exact: false}).count(), 0);
    await panel.getByRole("button", {name: "Close", exact: true}).click();
  } finally {
    await second.close();
  }
};
