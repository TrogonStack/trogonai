const assert = require("node:assert/strict");

module.exports = async function issueStatus(page) {
  const detail = page.locator("#detail");
  await detail.getByRole("button",{name:"Close",exact:true}).click();
  await page.getByRole("button",{name:"New issue"}).click();
  const editor = page.locator("#editor");
  await editor.getByLabel("Title",{exact:true}).fill("Review timetable");
  await editor.getByLabel("Channel",{exact:true}).fill("engineering");
  const initial = editor.getByLabel("Initial status");
  await initial.waitFor();
  assert.deepEqual(await initial.locator("option").allTextContents(),["Backlog","Todo","In progress","In review"]);
  await initial.selectOption("ISSUE_STATUS_IN_REVIEW");
  await editor.getByRole("button",{name:"Create issue"}).click();
  const card = page.locator(".card").filter({hasText:"Review timetable"});
  await card.getByRole("button",{name:"Review timetable",exact:true}).click();
  await detail.waitFor({state:"visible"});
  const status = detail.getByLabel("Issue status",{exact:true});
  assert.equal(await status.inputValue(),"ISSUE_STATUS_IN_REVIEW");
  await detail.getByLabel("Title",{exact:true}).fill("Draft title still here");
  assert.equal(await status.locator("option").count(),7);
  await detail.getByLabel("Description",{exact:true}).fill("Draft description survives status edits");
  const choose = async (value,state) => {
    const [response] = await Promise.all([page.waitForResponse(response => response.request().method() === "PATCH"
      && response.ok() && response.url().includes("/issues/")), status.selectOption(value)]);
    assert.equal((await response.json()).state,state);
    await page.waitForFunction(([input,value]) => input.value === value, [await status.elementHandle(),value]);
  };
  await choose("ISSUE_STATUS_DONE","ISSUE_STATE_CLOSED");
  await choose("ISSUE_STATUS_TODO","ISSUE_STATE_OPEN");
  assert.equal(await detail.getByLabel("Title",{exact:true}).inputValue(),"Draft title still here");
  assert.equal(await detail.getByLabel("Description",{exact:true}).inputValue(),"Draft description survives status edits");
  await status.selectOption("ISSUE_STATUS_DUPLICATE");
  const dialog = page.locator("#duplicate");
  await dialog.getByLabel("Canonical issue number or ID").fill("1");
  await dialog.getByRole("button",{name:"Mark duplicate"}).click();
  await dialog.waitFor({state:"hidden"});
  assert.equal(await status.inputValue(),"ISSUE_STATUS_DUPLICATE");
  await detail.getByRole("button",{name:"Save changes"}).click();
  await page.locator(".card").filter({hasText:"Draft title still here"}).waitFor();
};
