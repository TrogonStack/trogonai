import assert from "node:assert/strict";
import { signIn } from "./session.mjs";

export default async function issueEditor(page, ids) {
  const editor = page.locator("#editor");
  await page.getByRole("button",{name:"New issue",exact:true}).click();
  await editor.getByLabel("Title",{exact:true}).fill("Composer field acceptance");
  await editor.getByLabel("Channel",{exact:true}).fill("engineering");
  const type = editor.getByLabel("Shared issue type");
  await type.selectOption(ids.feature);
  const names = await type.locator("option").allTextContents();
  for (const name of ["Bug","Task","Feature"]) assert.ok(names.includes(name));
  await editor.getByLabel("Priority",{exact:true}).selectOption(ids.highPriority);
  await editor.getByLabel("Effort",{exact:true}).selectOption(ids.mediumEffort);
  await editor.getByLabel("Start date",{exact:true}).fill("2026-12-01");
  await editor.getByLabel("Target date",{exact:true}).fill("2026-12-11");
  await type.selectOption(ids.defect);
  await editor.getByLabel("Urgency",{exact:true}).selectOption(ids.urgent);
  await editor.getByLabel("Platforms",{exact:true}).selectOption([ids.linux,ids.mac]);
  await editor.getByText("Choose or create labels and milestones").click();
  await editor.getByLabel("New label name").fill("needs signoff");
  await editor.getByRole("button",{name:"Create label",exact:true}).click();
  let concurrentCreates = 0;
  await page.route("**/metadata/milestone-*", async route => {
    const url = route.request().url().replace(/milestone-[a-f0-9]+$/, "concurrent-milestone");
    const peer = await page.request.put(url,{headers:{authorization:"Bearer "+process.env.BOARD_TOKEN},
      data:{ifRevision:"0",entry:{name:"Winter release",milestone:{}}}});
    assert.equal(peer.status(),200);
    concurrentCreates++;
    await route.continue();
  },{times:1});
  await editor.getByLabel("New milestone name").fill("Winter release");
  await editor.getByRole("button",{name:"Create milestone",exact:true}).click();
  await page.waitForFunction(() => document.querySelector("#edit [name=milestone]").value === "Winter release");
  const [created] = await Promise.all([
    page.waitForResponse(r => r.request().method() === "POST" && r.url().endsWith("/issues")),
    editor.getByRole("button",{name:"Create issue"}).click()
  ]);
  assert.equal(concurrentCreates,1);
  const issue = await created.json();
  assert.equal(issue.tenantTypeId,ids.defect);
  assert.equal(issue.tenantFields[ids.priority].singleSelect,ids.highPriority);
  assert.equal(issue.tenantFields[ids.effort].singleSelect,ids.mediumEffort);
  assert.equal(issue.tenantFields[ids.startDate].date,"2026-12-01");
  assert.equal(issue.tenantFields[ids.targetDate].date,"2026-12-11");
  assert.deepEqual(issue.tenantFields[ids.platforms].multiSelect.values.sort(),[ids.linux,ids.mac].sort());
  assert.deepEqual(issue.labels,["needs signoff"]);
  assert.equal(issue.milestone,"Winter release");
  await page.getByRole("checkbox",{name:"Select issue "+issue.number,exact:true}).check();
  const bulk = page.locator("#bulk");
  await bulk.getByLabel("Bulk action").selectOption("sharedFields");
  await bulk.getByLabel("Shared issue type").selectOption(ids.defect);
  await bulk.getByLabel("Platforms",{exact:true}).selectOption([ids.mac]);
  const [updated] = await Promise.all([
    page.waitForResponse(r => r.request().method() === "PATCH" && r.url().endsWith("/issues/"+issue.id)),
    bulk.getByRole("button",{name:"Apply",exact:true}).click()
  ]);
  const result = await updated.json();
  assert.deepEqual(result.tenantFields[ids.platforms].multiSelect.values,[ids.mac]);
  assert.equal(result.tenantFields[ids.urgency].singleSelect,ids.urgent);
  await page.getByRole("button",{name:"Composer field acceptance",exact:true}).click();
  const detail = page.locator("#detail");
  await detail.getByText("Choose or create labels and milestones").click();
  await detail.getByLabel("New label name").fill("docs ready");
  await detail.getByRole("button",{name:"Create label",exact:true}).click();
  await page.waitForFunction(() => document.querySelector("#issueForm [name=labels]").value.includes("docs ready"));
  const [saved] = await Promise.all([
    page.waitForResponse(r => r.request().method() === "PATCH" && r.url().endsWith("/issues/"+issue.id)),
    detail.getByRole("button",{name:"Save changes",exact:true}).click()
  ]);
  assert.deepEqual((await saved.json()).labels.sort(),["docs ready","needs signoff"]);
  const base = process.env.BOARD_ENDPOINT + "/v1alpha1/boards/" + process.env.BOARD_ID;
  const grant = await page.request.post(base + ":mutate",{headers:{authorization:"Bearer "+process.env.BOARD_TOKEN},
    data:{grant:{id:"composer-reader",pattern:"*",grantee:{person:"observer"},permissions:["PERMISSION_READ"]}}});
  assert.equal(grant.status(),200);
  const reader = await page.context().browser().newPage();
  try {
    await signIn(reader, process.env.BOARD_TEST_READER);
    await reader.goto(process.env.BOARD_ENDPOINT + "/board");
    await reader.getByLabel("Board ID",{exact:true}).fill(process.env.BOARD_ID);
    await reader.getByRole("button",{name:"Connect",exact:true}).click();
    await reader.getByRole("button",{name:"New issue",exact:true}).click();
    const form = reader.locator("#edit");
    await form.getByText("Choose or create labels and milestones").click();
    await form.getByLabel("Existing milestone").selectOption("Winter release");
    assert.equal(await form.getByLabel("Milestone",{exact:true}).inputValue(),"Winter release");
    await form.getByLabel("New label name").fill("unauthorized label");
    const [denied] = await Promise.all([
      reader.waitForResponse(r => r.request().method() === "PUT" && r.url().includes("/metadata/")),
      form.getByRole("button",{name:"Create label",exact:true}).click()
    ]);
    assert.equal(denied.status(),403);
    assert.equal(await form.getByLabel("Labels (comma separated)").inputValue(),"");
  } finally { await reader.close(); }
};
