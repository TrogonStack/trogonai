import assert from "node:assert/strict";
import { signIn, loadPlaywright } from "./session.mjs";

const { chromium } = await loadPlaywright();

async function connect(page, stage) {
  await page.getByLabel("Board ID", {exact: true}).fill(process.env.BOARD_ID);
  await page.getByRole("button", {name: "Connect", exact: true}).click();
  try {
    await page.getByRole("heading", {name: "Issues", exact: true}).waitFor();
  } catch (error) {
    const status = await page.locator("#status").textContent().catch(() => "");
    process.stderr.write(stage + " connect failed at " + page.url() + ": " + (status || "no status") + "\n");
    throw error;
  }
}

async function verify() {
  const browser = await chromium.launch({
    headless: true,
    executablePath: process.env.BOARD_TEST_CHROMIUM,
  });
  try {
    const page = await browser.newPage();
    page.setDefaultTimeout(12000);
    await signIn(page, process.env.BOARD_TOKEN);
    await page.goto(process.env.BOARD_ENDPOINT + "/board");
    await connect(page, "owner initial");

    await page.getByRole("button", {name: "GitHub automation", exact: true}).click();
    const dialog = page.getByRole("dialog", {name: "GitHub automation"});
    await dialog.waitFor();
    await dialog.getByLabel("Enabled", {exact: true}).check();
    await dialog.getByLabel("GitHub integration ID", {exact: true}).fill("app");
    await dialog.getByLabel("Rule repository ID", {exact: true}).fill("42");
    await dialog.getByLabel("Allowed base branch", {exact: true}).fill("main");
    await dialog.getByLabel("Required approvals", {exact: true}).fill("1");
    await dialog.getByLabel("Draft base status", {exact: true}).selectOption("ISSUE_STATUS_IN_PROGRESS");
    await dialog.getByLabel("Draft step", {exact: true}).fill("wfs_implementing-step");
    await dialog.getByLabel("Ready for review base status", {exact: true}).selectOption("ISSUE_STATUS_IN_REVIEW");
    await dialog.getByLabel("Ready for review step", {exact: true}).fill("wfs_review-step");
    await dialog.getByLabel("Merged base status", {exact: true}).selectOption("ISSUE_STATUS_DONE");
    await dialog.getByLabel("Merged step", {exact: true}).fill("wfs_done-step");
    await dialog.getByRole("button", {name: "Save rule", exact: true}).click();
    await page.getByText("GitHub automation rule saved", {exact: true}).waitFor();

    await dialog.getByLabel("Issue ID", {exact: true}).fill(process.env.BOARD_ISSUE_ID);
    await dialog.getByLabel("Link repository ID", {exact: true}).fill("42");
    await dialog.getByLabel("Pull request number", {exact: true}).fill("7");
    await dialog.getByLabel("Role", {exact: true}).selectOption("closing");
    await dialog.getByLabel("Confirmed by a maintainer", {exact: true}).check();
    const [linkResponse] = await Promise.all([
      page.waitForResponse(response => response.request().method() === "PUT" && response.url().includes("/github-links/")),
      dialog.getByRole("button", {name: "Save link", exact: true}).click(),
    ]);
    if (!linkResponse.ok()) {
      throw new Error("save link failed: " + linkResponse.status() + " " + await linkResponse.text());
    }
    await page.getByText("GitHub pull request link saved", {exact: true}).waitFor();
    await dialog.getByText("#7 · issue " + process.env.BOARD_ISSUE_ID + " · closing · confirmed").waitFor();

    await dialog.getByRole("button", {name: "Re-evaluate current evidence", exact: true}).click();
    await page.getByText("GitHub automation re-evaluated", {exact: true}).waitFor();
    await dialog.getByText(/pending verification: current pull request state has not been observed/).waitFor();
    await dialog.getByRole("button", {name: "Close", exact: true}).click();

    await page.reload();
    await connect(page, "owner reload");
    await page.getByRole("button", {name: "GitHub automation", exact: true}).click();
    await dialog.waitFor();
    assert.equal(await dialog.getByLabel("Rule repository ID", {exact: true}).inputValue(), "42");
    assert.equal(await dialog.getByLabel("Ready for review step", {exact: true}).inputValue(), "wfs_review-step");
    await dialog.getByText("#7 · issue " + process.env.BOARD_ISSUE_ID + " · closing · confirmed").waitFor();
    await dialog.getByText(/pending verification: current pull request state has not been observed/).waitFor();
    await dialog.getByRole("button", {name: "Close", exact: true}).click();

    const observer = await browser.newPage();
    observer.setDefaultTimeout(12000);
    await signIn(observer, process.env.BOARD_TEST_READER);
    await observer.goto(process.env.BOARD_ENDPOINT + "/board");
    await connect(observer, "observer");
    await observer.getByRole("button", {name: "GitHub automation", exact: true}).click();
    const denied = observer.getByRole("dialog", {name: "GitHub automation"});
    await denied.waitFor();
    await denied.getByRole("alert").waitFor();
    assert.match((await denied.getByRole("alert").textContent()) || "", /permission|denied/i);
    assert.equal(await denied.getByLabel("GitHub integration ID").count(), 0);
    assert.doesNotMatch((await denied.textContent()) || "", /Browser verified merge/);
  } finally {
    await browser.close();
  }
}

verify().catch(error => {
  const token = process.env.BOARD_TOKEN || "";
  process.stderr.write(error.message.replaceAll(token, "[credential]") + "\n");
  process.exitCode = 1;
});
