import assert from "node:assert/strict";
import { signIn, loadPlaywright } from "./session.mjs";

const { chromium } = await loadPlaywright();

function click(dialog, name) {
  return dialog.getByRole("button", {name, exact:true}).click();
}

async function open(browser, token) {
  const page = await browser.newPage();
  page.setDefaultTimeout(10000);
  await signIn(page, token);
  await page.goto(process.env.BOARD_ENDPOINT + "/board");
  await page.getByLabel("Board ID", {exact:true}).fill(process.env.BOARD_ID);
  await click(page, "Connect");
  await click(page, "Projects");
  return page.getByRole("dialog", {name:"Projects", exact:true});
}

async function create(dialog) {
  await dialog.getByLabel("Project name").fill("Billing reliability");
  await dialog.getByLabel("Lead ID").fill("owner");
  await dialog.getByLabel("Outcome").fill("No missed invoices");
  await dialog.getByLabel("Start").fill("2026-01-01");
  await dialog.getByLabel("Target").fill("2026-04-01");
  await click(dialog, "Create project");
  await dialog.getByText("No eligible issues").waitFor();
  for (const [board, number, count] of [
    [process.env.BOARD_ID, "1", 1], [process.env.BOARD_ID, "2", 2], [process.env.BOARD_OTHER, "1", 3],
  ]) {
    await dialog.getByLabel("Source board ID").fill(board);
    await dialog.getByLabel("Issue number or ID").fill(number);
    if (count === 1) await dialog.getByLabel("Planned target").fill("2026-03-01");
    await click(dialog, "Link issue");
    await dialog.locator(".member-link").nth(count - 1).waitFor();
  }
  await dialog.getByText("New milestone", {exact:true}).click();
  await dialog.getByLabel("Milestone name").fill("Review");
  await dialog.getByLabel("Milestone date").fill("2026-02-01");
  await click(dialog, "Add milestone");
  await dialog.getByText("Edit milestone", {exact:true}).click();
  await dialog.getByLabel("Milestone date").filter({visible:true}).fill("2026-02-15");
  await click(dialog, "Save milestone");
  await dialog.getByText("2026-02-15 · Review").waitFor();
  await dialog.getByText("New health update").click();
  await dialog.getByRole("combobox", {name:"Health", exact:true}).selectOption("at_risk");
  await dialog.getByLabel("Update date").fill("2026-02-03");
  await dialog.getByLabel("Explanation").fill("Review pending");
  await dialog.page().route("**/projects/*", async route => {
    const result = await route.fetch();
    assert.ok(result.ok());
    await route.abort();
  }, {times:1});
  await click(dialog, "Post update");
  await dialog.getByRole("alert").waitFor();
  await click(dialog, "Post update");
  await dialog.locator(".project-summary").getByText(/Review pending/).waitFor();
}

async function verify() {
  const browser = await chromium.launch({executablePath:process.env.BOARD_TEST_CHROMIUM});
  try {
    const owner = await open(browser, process.env.BOARD_TOKEN);
    if (process.argv[2] === "create") await create(owner);
    await owner.getByText("1 of 2 eligible issues complete (50%)").waitFor();
    await owner.getByText("2026-02-15 · Review").waitFor();
    await owner.getByText("2026-03-01 · Target · Fix billing").waitFor();
    await owner.locator(".project-summary").getByText("At risk · 2026-02-03 · owner · Review pending").waitFor();
    await owner.getByText("Health history").click();
    assert.equal(await owner.locator("details").getByText(/Review pending/).count(), 1);
    const reader = await open(browser, process.env.BOARD_TEST_READER);
    await reader.getByText("1 of 1 eligible issues complete (100%)").waitFor();
    for (const dialog of [owner, reader]) await dialog.getByText("Visible issues only").waitFor();
    assert.equal(await reader.locator(".member-link").count(), 2);
    assert.equal(await reader.getByText(/Private follow-up/).count(), 0);
    assert.equal(await reader.getByText("Edit project").count(), 0);
    await reader.page().route("**/projects", route => route.fulfill({status:403,json:{message:"Access revoked"}}));
    await click(reader, "Refresh");
    await reader.getByText("Access revoked").waitFor();
    assert.equal(await reader.locator("#projectPanel").textContent(), "");
    assert.equal(await reader.locator("#projectPicker").textContent(), "");
    await click(owner, "#1 Private follow-up");
    await owner.page().locator("#detail[open]").waitFor();
  } finally {
    await browser.close();
  }
}

verify().catch(error => {
  process.stderr.write(error.message.replaceAll(process.env.BOARD_TOKEN, "[credential]")
    .replaceAll(process.env.BOARD_TEST_READER, "[credential]") + "\n");
  process.exitCode = 1;
});
