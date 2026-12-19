import assert from "node:assert/strict";
import { signIn, loadPlaywright } from "./session.mjs";

const { chromium } = await loadPlaywright();

async function connect(page, token) {
  await signIn(page, token);
  await page.goto(process.env.BOARD_ENDPOINT + "/board");
  await page.getByLabel("Board ID", {exact: true}).fill(process.env.BOARD_ID);
  await page.getByRole("button", {name: "Connect", exact: true}).click();
  await page.getByRole("heading", {name: "Issues", exact: true}).waitFor();
}

async function openReport(page) {
  await page.getByRole("button", {name: "Insights", exact: true}).click();
  const dialog = page.getByRole("dialog", {name: "Insights", exact: true});
  await dialog.waitFor();
  await dialog.getByLabel("From (UTC, inclusive)").fill("2020-01-01");
  await dialog.getByLabel("To (UTC, exclusive)").fill("2999-01-01");
  await dialog.getByRole("button", {name: "Run report", exact: true}).click();
  await dialog.getByText("Complete history.", {exact: true}).waitFor();
  return dialog;
}

async function verify() {
  const browser = await chromium.launch({headless: true, executablePath: process.env.BOARD_TEST_CHROMIUM});
  try {
    const owner = await browser.newPage();
    await connect(owner, process.env.BOARD_TOKEN);
    const report = await openReport(owner);
    assert.equal(await report.locator("#insightsThroughput").textContent(), "1");
    assert.equal(await report.locator("#insightsSample").textContent(), "1");
    const issue = report.getByRole("button", {name: /^Open issue #1: Browser completion$/});
    await issue.waitFor();
    await issue.click();
    await owner.locator("#detail[open]").waitFor();
    assert.equal(await owner.locator("#issueHeading").textContent(), "Issue #1");
    await owner.locator("#detail").getByRole("button", {name: "Close", exact: true}).click();

    const reader = await browser.newPage();
    await connect(reader, process.env.BOARD_TEST_READER);
    const hidden = await openReport(reader);
    assert.equal(await hidden.locator("#insightsThroughput").textContent(), "0");
    assert.equal(await hidden.getByText("Browser completion", {exact: false}).count(), 0);
    assert.equal(await hidden.locator("#insightsMedian").textContent(), "No median");
    await reader.close();

    const refresh = await openReport(owner);
    await refresh.locator("#insightsSample").click();
    assert.equal(await refresh.locator("#insightsIssues button").count(), 1);
    await refresh.locator("#insightsExcluded").click();
    assert.equal(await refresh.locator("#insightsIssues button").count(), 0);
    await refresh.locator("#insightsThroughput").click();
    await owner.route("**/insights?*", route => route.fulfill({
      status: 403, json: {message: "Access revoked"},
    }));
    await refresh.getByRole("button", {name: "Run report", exact: true}).click();
    await refresh.getByText("Access revoked").waitFor();
    assert.equal(await refresh.locator("#insightsThroughput").textContent(), "");
    assert.equal(await refresh.locator("#insightsIssues").textContent(), "");
    assert.equal(await refresh.locator("#insightsLastProcessed").textContent(), "");
  } finally {
    await browser.close();
  }
}

verify().catch(error => {
  process.stderr.write(error.message.replaceAll(process.env.BOARD_TOKEN, "[credential]").replaceAll(process.env.BOARD_TEST_READER, "[credential]") + "\n");
  process.exitCode = 1;
});
