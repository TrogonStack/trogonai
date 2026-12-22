import assert from "node:assert/strict";
import { signIn } from "./session.mjs";

export default async function clone(page, ids) {
  const {BOARD_ENDPOINT:endpoint, BOARD_TOKEN:token, BOARD_ID:board} = process.env;
  const headers = {Authorization:"Bearer " + token,"Content-Type":"application/json"};
  const response = await fetch(endpoint + "/v1alpha1/boards/" + board + "/issues", {method:"POST",headers,
    body:JSON.stringify({title:"Clone source",body:"Review with @observer",channel:"engineering",
      tenantTypeId:ids.defect,tenantFields:{[ids.platforms]:{multiSelect:{values:[ids.linux,ids.mac]}}}})});
  assert.equal(response.ok,true);
  const source = await response.json();
  const url = new URL("/board",endpoint);
  url.search = new URLSearchParams({board,issue:source.id});
  await signIn(page, token);
  await page.goto(url.href);
  await page.getByRole("button",{name:"Connect",exact:true}).click();
  await page.getByText("Clone issue",{exact:true}).click();
  await page.getByRole("button",{name:"Prepare clone"}).click();
  const title = page.getByLabel("Clone title",{exact:true});
  await title.waitFor();
  assert.equal(await title.inputValue(),"Clone source");
  await title.fill("Discarded draft");
  const status = page.getByRole("combobox",{name:"Issue status",exact:true});
  const updateStatus = value => Promise.all([
    page.waitForResponse(r => r.request().method() === "PATCH" && r.url().endsWith("/issues/"+source.id) && r.ok()),
    status.selectOption(value)
  ]);
  await updateStatus("ISSUE_STATUS_DONE");
  await page.locator("#clone").waitFor({state:"hidden",timeout:4000});
  assert.equal(await title.inputValue(),"");
  await updateStatus("ISSUE_STATUS_BACKLOG");
  await page.getByText("Clone issue",{exact:true}).waitFor();
  await page.getByText("Clone issue",{exact:true}).click();
  assert.equal(await title.isVisible(),false);
  const [prepared] = await Promise.all([
    page.waitForResponse(r => r.url().endsWith(":prepareClone") && r.ok()),
    page.getByRole("button",{name:"Prepare clone"}).click()
  ]);
  assert.equal((await prepared.json()).sourceRevision,"3");
  await title.waitFor();
  assert.equal(await title.inputValue(),"Clone source");
  assert.equal(await page.getByLabel("Clone description").inputValue(),"Review with @observer");
  const platforms = page.getByRole("listbox",{name:"Shared field: Platforms"});
  assert.deepEqual(await platforms.locator("option:checked").allTextContents(),["Linux","macOS"]);
  await platforms.selectOption([ids.mac]);
  await title.fill("Edited clone");
  await page.getByRole("button",{name:"Create clone",exact:true}).click();
  await page.waitForURL(url => url.searchParams.get("issue") !== source.id && url.searchParams.get("board") === board);
  await page.waitForFunction(() => document.querySelector("#issueForm input[name=title]").value === "Edited clone");
  await page.waitForFunction(() => document.querySelector("#tenantFields select[aria-label=Platforms]")?.selectedOptions.length === 1);
  assert.deepEqual(await page.locator("#tenantFields select[aria-label=Platforms] option:checked").allTextContents(),["macOS"]);
  await signIn(page, token);
  await page.goto(url.href);
  await page.getByRole("button",{name:"Connect",exact:true}).click();
  await page.waitForFunction(() => document.querySelector("#issueForm input[name=title]").value === "Clone source");
};
