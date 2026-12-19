import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";

async function exerciseForms(page) {
  const dialog = page.locator("#issue-forms");
  await page.getByRole("button", { name: "Issue forms", exact: true }).click();
  await dialog.getByRole("button", { name: "Publish form", exact: true }).click();
  await dialog.getByLabel("Form ID").fill("browser-report");
  const definition = {
    name: "Browser report", channel: "eng", defaultTitle: "Filed from browser form",
    elements: [
      { question: { id: "details", label: "Report details", required: true, textarea: {} } },
      { question: { id: "audience", label: "Audience", select: {values:["engineering","support"]}, defaultAnswer: {choice:"engineering"} } },
      { question: { id: "files", label: "Supporting files", required: true, upload: {} } },
      { question: { id: "checks", label: "Checks", multiSelect: {options:["reproduced","verified"],requiredOptions:["verified"]} } },
    ],
  };
  await dialog.getByLabel("Form definition (JSON)").fill(JSON.stringify(definition));
  await dialog.getByRole("button", {name:"Publish",exact:true}).click();
  await dialog.getByRole("button", {name:"Browser report",exact:true}).click();
  await dialog.getByLabel("Report details", {exact:false}).fill("The integration completed.");
  assert.equal(await dialog.getByLabel("Audience").inputValue(),"engineering");
  await dialog.getByLabel("verified", {exact:true}).check();
  const payload = Buffer.from([0, 255, 129, 60, 33, 127]);
  const filename = "résumé Ω.html";
  await dialog.getByLabel("Supporting files").setInputFiles({name: filename, mimeType: "text/html", buffer: payload});
  const filed = page.waitForResponse((r)=>r.url().includes("/issue-forms/browser-report:submit")&&r.request().method()==="POST");
  await dialog.getByRole("button",{name:"Create issue",exact:true}).click();
  const result=await filed;
  assert.equal(result.ok(),true);
  const issue=await result.json();
  assert.equal(issue.title,"Filed from browser form");
  assert.match(issue.body,/The integration completed/);
  assert.match(issue.body,/- verified/);
  await dialog.waitFor({state:"hidden"});
  await page.getByRole("button",{name:"Filed from browser form",exact:true}).click();
  const downloading = page.waitForEvent("download");
  await page.getByRole("button",{name:filename,exact:true}).click();
  const download = await downloading;
  assert.equal(download.suggestedFilename(), filename);
  assert.deepEqual(await readFile(await download.path()), payload);
  await page.locator("#detail").getByRole("button",{name:"Close",exact:true}).click();
  await page.getByRole("button",{name:"Issue forms",exact:true}).click();
  await dialog.getByRole("button",{name:"Edit Browser report",exact:true}).click();
  const current=JSON.parse(await dialog.getByLabel("Form definition (JSON)").inputValue());
  current.name="Revised browser report";
  await dialog.getByLabel("Form definition (JSON)").fill(JSON.stringify(current));
  await dialog.getByRole("button",{name:"Save changes",exact:true}).click();
  await dialog.getByRole("button",{name:"Edit Revised browser report",exact:true}).click();
  await dialog.getByRole("button",{name:"Delete form",exact:true}).click();
  await dialog.getByRole("button",{name:"Delete form",exact:true}).click();
  await dialog.getByRole("button",{name:"Publish form",exact:true}).waitFor();
  assert.equal(await dialog.getByRole("button",{name:"Revised browser report",exact:true}).count(),0);
  await dialog.getByRole("button",{name:"Close",exact:true}).click();
}

export { exerciseForms };
