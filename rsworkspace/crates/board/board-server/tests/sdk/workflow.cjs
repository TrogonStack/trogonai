const assert = require("node:assert/strict");

module.exports = async function workflow(page) {
  await page.evaluate(() => {
    for (const dialog of document.querySelectorAll("dialog[open]")) dialog.close();
  });
  await page.getByRole("button",{name:"Workflow",exact:true}).click();
  const dialog = page.locator("#workflowEditor");
  await dialog.waitFor({state:"visible"});
  const addStep = async (name, position) => {
    const form = dialog.locator("#workflowAdd");
    await form.getByLabel("Step name",{exact:true}).fill(name);
    await form.getByRole("combobox",{name:"Base status",exact:true}).selectOption("ISSUE_STATUS_IN_PROGRESS");
    await form.getByLabel("Position",{exact:true}).fill(String(position));
    await form.getByRole("button",{name:"Add step",exact:true}).click();
    await dialog.getByLabel("Name for " + name,{exact:true}).waitFor();
  };
  await addStep("Investigating", 3);
  await addStep("Implementing", 4);
  assert.equal(await dialog.locator(".workflow-row").count(), 9);
  await dialog.getByRole("button",{name:"Close",exact:true}).click();
  await dialog.waitFor({state:"hidden"});
  assert.equal(await page.locator(".column").count(), 9);

  await page.getByRole("button",{name:"New issue",exact:true}).click();
  const editor = page.locator("#editor");
  await editor.getByLabel("Title",{exact:true}).fill("Workflow acceptance");
  await editor.getByLabel("Channel",{exact:true}).fill("engineering");
  await editor.getByLabel("Initial status",{exact:true}).selectOption({label:"Investigating"});
  await editor.getByRole("button",{name:"Create issue",exact:true}).click();
  const investigating = page.locator(".column").filter({has:page.getByRole("heading",{name:/^Investigating/})});
  const card = investigating.locator(".card").filter({hasText:"Workflow acceptance"});
  await card.waitFor();

  await card.getByRole("button",{name:"Workflow acceptance",exact:true}).click();
  const detail = page.locator("#detail");
  await detail.waitFor({state:"visible"});
  const status = detail.getByLabel("Issue status",{exact:true});
  await status.selectOption({label:"Implementing"});
  await detail.getByRole("button",{name:"Close",exact:true}).click();
  await detail.waitFor({state:"hidden"});
  const implementing = page.locator(".column").filter({has:page.getByRole("heading",{name:/^Implementing/})});
  const implementingCard = implementing.locator(".card").filter({hasText:"Workflow acceptance"});
  await implementingCard.waitFor();

  await page.getByRole("button",{name:"Workflow",exact:true}).click();
  await dialog.waitFor({state:"visible"});
  const rename = dialog.getByLabel("Name for Investigating",{exact:true});
  await rename.fill("Research");
  await rename.locator("xpath=following-sibling::button[1]").click();
  await dialog.getByLabel("Name for Research",{exact:true}).waitFor();
  await dialog.getByRole("button",{name:"Close",exact:true}).click();
  await page.getByRole("heading",{name:/^Research/}).waitFor();

  await implementingCard.getByRole("combobox").selectOption({label:"Research"});
  const researchCard = page.locator(".column")
    .filter({has:page.getByRole("heading",{name:/^Research/})})
    .locator(".card")
    .filter({hasText:"Workflow acceptance"});
  await researchCard.waitFor();
  await page.getByRole("button",{name:"Workflow",exact:true}).click();
  await dialog.waitFor({state:"visible"});
  const row = dialog.locator('input[aria-label="Name for Research"]').locator("xpath=parent::*");
  await row.waitFor();
  await row.getByRole("button",{name:"Retire",exact:true}).click();
  const retire = page.locator("#retireStep");
  await retire.getByRole("combobox",{name:"Replacement",exact:true}).selectOption({label:"Implementing"});
  await retire.getByRole("button",{name:"Retire step",exact:true}).click();
  await retire.waitFor({state:"hidden"});
  await dialog.getByRole("button",{name:"Close",exact:true}).click();
  await implementing.locator(".card").filter({hasText:"Workflow acceptance"}).waitFor();
};
