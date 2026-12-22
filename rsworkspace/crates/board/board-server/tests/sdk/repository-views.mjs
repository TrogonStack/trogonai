import assert from "node:assert/strict";
import { signIn } from "./session.mjs";

export default async function repositoryViews(page) {
  const base = process.env.BOARD_ENDPOINT + "/v1alpha1/boards/" + process.env.BOARD_ID;
  async function request(path, method, data, token = process.env.BOARD_TOKEN) {
    return page.request.fetch(base+path,{method,headers:{Authorization:"Bearer "+token},data});
  }
  const headers={Authorization:"Bearer "+process.env.BOARD_TOKEN};
  const {releaseTargets, web, ios, privatePlatform} = await page.evaluate(async () => {
    const {ulid} = await import("/resource-id.js");
    return {releaseTargets:"def_" + ulid(), web:"opt_" + ulid(), ios:"opt_" + ulid(), privatePlatform:"opt_" + ulid()};
  });
  const field = name => ({name:"Release targets",field:{visibility:"public",multiSelect:{options:[
    {id:web,name,color:"004400"},{id:ios,name:"Mobile",color:"001188"},{id:privatePlatform,name:"Private platform",color:"660000"},
  ]}}});
  const sharedDef = process.env.BOARD_ENDPOINT + "/v1alpha1/issue-definitions/" + releaseTargets;
  assert.equal((await page.request.put(sharedDef,{headers,data:{definition:field("Web")}})).status(),200);
  const localDef = name => ({name,multiSelectField:{options:["East","West"]}});
  const local = await request("/metadata/regions","PUT",{entry:localDef("Regions")});
  assert.equal(local.status(),200);
  for (const [suffix, channel, status] of [
    ["first", "reports", "ISSUE_STATUS_IN_PROGRESS"],
    ["second", "reports", "ISSUE_STATUS_BACKLOG"],
    ["private", "private", "ISSUE_STATUS_TODO"],
  ]) {
    const fields = suffix === "first" ? {Regions:{multiSelect:{values:["West","East"]}}} : {};
    const ids = suffix === "first" ? [ios,web] : suffix === "private" ? [privatePlatform] : [];
    const tenantFields = ids.length ? {[releaseTargets]:{multiSelect:{values:ids}}} : {};
    const response = await request("/issues","POST",{title:"Rview "+suffix,channel,status,labels:["triage"],fields,tenantFields});
    assert.equal(response.ok(), true);
  }
  const ownerGrant = await request(":mutate","POST",{grant:{id:"reports-owner",pattern:"reports",grantee:{person:"owner"},permissions:["PERMISSION_READ","PERMISSION_POST","PERMISSION_MANAGE"]}});
  assert.equal(ownerGrant.ok(),true);
  const permission = await request(":mutate","POST",{grant:{id:"repository-views",pattern:"reports",grantee:{person:"observer"},permissions:["PERMISSION_READ"]}});
  assert.equal(permission.ok(),true);
  const filter = page.getByLabel("Filter issues");
  await page.getByRole("button",{name:"All issues",exact:true}).click();
  await filter.fill("Rview");
  await page.getByRole("button",{name:"Search",exact:true}).click();
  await page.getByRole("button",{name:"View options",exact:true}).click();
  const options=page.getByRole("dialog",{name:"View options"});
  await options.getByLabel("Sort issues").selectOption("created-asc");
  await options.getByLabel("Swimlanes").selectOption("REPOSITORY_SWIMLANE_CHANNEL");
  await options.getByLabel("Duplicate",{exact:true}).uncheck();
  await options.getByLabel("Labels",{exact:true}).uncheck();
  await options.getByLabel("Assignees",{exact:true}).check();
  await options.getByRole("button",{name:"Apply options"}).click();
  const reports = page.locator(".swimlane").filter({has:page.getByRole("heading",{name:"reports",exact:true})});
  await reports.getByRole("button",{name:"Rview first",exact:true}).waitFor();
  assert.equal(await reports.locator(".column").count(),6);
  assert.equal(await reports.getByText("triage",{exact:true}).count(),0);
  await page.getByRole("button",{name:"Save view",exact:true}).click();
  await page.getByLabel("Name",{exact:true}).fill("Repository planning");
  await page.getByLabel(/^Visibility/).selectOption("shared");
  await page.getByRole("button",{name:"Save",exact:true}).click();
  await page.getByRole("button",{name:"Repository planning",exact:true}).waitFor();
  const views = await (await request("/views","GET")).json();
  const saved = views.views.find(view => view.name === "Repository planning");
  assert.deepEqual(saved.presentation.hiddenColumns,["ISSUE_STATUS_DUPLICATE"]);
  assert.equal(saved.presentation.showLabels,false);
  const path="/views/shared/"+saved.viewId;
  const withoutPresentation = await request(path,"PUT",{name:saved.name,layout:saved.layout,query:saved.query,ifRevision:saved.revision});
  assert.equal(withoutPresentation.ok(),true);
  const invalid = await request(path,"PUT",{name:saved.name,layout:saved.layout,ifRevision:(await withoutPresentation.json()).revision,
    presentation:{hiddenColumns:["ISSUE_STATUS_TODO","ISSUE_STATUS_TODO"]}});
  assert.equal(invalid.status(),400);
  assert.deepEqual((await withoutPresentation.json()).presentation,saved.presentation);
  const grouped = await request("/views/shared/grouped","PUT",{name:"Release targets",layout:"board",query:"Rview",
    presentation:{multiSelectSwimlane:{tenantFieldId:releaseTargets}}});
  assert.equal(grouped.status(),200);
  assert.equal((await request("/views/shared/bad","PUT",{name:"Bad",layout:"board",
    presentation:{swimlane:"REPOSITORY_SWIMLANE_CHANNEL",multiSelectSwimlane:{boardFieldId:"regions"}}})).status(),400);
  assert.equal((await page.request.put(sharedDef,{headers,data:{ifRevision:"1",definition:field("Browser")}})).status(),200);
  await page.getByRole("button",{name:"View options",exact:true}).click();
  await options.getByLabel("Swimlanes").selectOption("board:regions");
  await options.getByRole("button",{name:"Apply options"}).click();
  await page.getByRole("heading",{name:"East",exact:true}).waitFor();
  await page.getByRole("heading",{name:"West",exact:true}).waitFor();
  const rename=await request("/metadata/regions","PUT",{ifRevision:(await local.json()).revision,entry:localDef("Territories")});
  assert.equal(rename.status(),200);
  await Promise.all([
    page.waitForResponse(r => r.url().includes("/metadata?kind=")),
    page.getByRole("button",{name:"Search",exact:true}).click(),
  ]);
  await page.getByRole("button",{name:"View options",exact:true}).click();
  await options.getByRole("option",{name:"Territories",exact:true}).waitFor({state:"attached"});
  assert.equal(await options.getByLabel("Swimlanes").inputValue(),"board:regions");
  await options.getByRole("button",{name:"Apply options"}).click();
  await page.getByRole("heading",{name:"West",exact:true}).waitFor();
  assert.equal((await request("/views/shared/local","PUT",{name:"Local regions",layout:"board",query:"Rview",
    presentation:{multiSelectSwimlane:{boardFieldId:"regions"}}})).status(),200);
  const reader = await page.context().browser().newPage();
  try {
    await signIn(reader, process.env.BOARD_TEST_READER);
    await reader.goto(process.env.BOARD_ENDPOINT + "/board");
    await reader.getByRole("textbox",{name:"Board ID",exact:true}).fill(process.env.BOARD_ID);
    await reader.getByRole("button",{name:"Connect",exact:true}).click();
    await reader.getByRole("button",{name:"Repository planning",exact:true}).click();
    await reader.getByRole("heading",{name:"reports",exact:true}).waitFor();
    await reader.getByRole("button",{name:"Pin view",exact:true}).click();
    await reader.getByRole("button",{name:"Unpin view",exact:true}).waitFor();
    const ownerViews = await (await request("/views","GET")).json();
    assert.equal(Boolean(ownerViews.views.find(v => v.viewId === saved.viewId).pinned),false);
    await reader.getByRole("button",{name:"Collapse saved views",exact:true}).click();
    await reader.getByRole("button",{name:"All issues",exact:true}).click();
    await reader.getByRole("button",{name:"Repository planning",exact:true}).click();
    await reader.getByRole("heading",{name:"reports",exact:true}).waitFor();
    assert.equal(await reader.getByRole("button",{name:"Expand saved views",exact:true}).getAttribute("aria-expanded"),"false");
    assert.equal(await reader.locator(".swimlane").count(),1);
    assert.equal(await reader.locator(".column").count(),6);
    assert.equal(await reader.getByText("Rview private",{exact:true}).count(),0);
    await reader.route("**/issues:search", route => route.continue({
      postData: JSON.stringify({...route.request().postDataJSON(),pageSize:1}),
    }));
    await reader.getByLabel("Layout",{exact:true}).selectOption("list");
    const titles=reader.locator(".list .issue-link");
    await titles.first().waitFor();
    await reader.locator("#more").click();
    await titles.nth(1).waitFor();
    assert.deepEqual(await titles.allTextContents(),["Rview first","Rview second"]);
    await reader.getByRole("button",{name:"View options",exact:true}).click();
    const restored=reader.getByRole("dialog",{name:"View options"});
    assert.equal(await restored.getByLabel("Sort issues").inputValue(),"created-asc");
    assert.equal(await restored.getByLabel("Labels",{exact:true}).isChecked(),false);
    assert.equal(await restored.getByLabel("Assignees",{exact:true}).isChecked(),true);
    await restored.getByLabel("Sort issues").selectOption("created-desc");
    await restored.getByRole("button",{name:"Apply options"}).click();
    await reader.waitForFunction(() => document.querySelector(".list .issue-link")?.textContent === "Rview second");
    await reader.getByRole("button",{name:"Unpin view",exact:true}).click();
    await reader.locator("#views").getByRole("button",{name:"Repository planning",exact:true}).waitFor({state:"detached"});
    await reader.getByRole("button",{name:"Expand saved views",exact:true}).click();
    await reader.locator("#views").getByRole("button",{name:"Repository planning",exact:true}).waitFor();
    await reader.getByRole("button",{name:"Local regions",exact:true}).click();
    await reader.getByText("2 issues. Saved swimlane field is unavailable.",{exact:true}).waitFor();
    await reader.getByRole("button",{name:"Release targets",exact:true}).click();
    const lane = name => reader.locator(".swimlane").filter({has:reader.getByRole("heading",{name,exact:true})});
    await lane("Browser").getByRole("button",{name:"Rview first"}).waitFor();
    await lane("Mobile").getByRole("button",{name:"Rview first"}).waitFor();
    await lane("No selection").getByRole("button",{name:"Rview second"}).waitFor();
    assert.equal(await reader.getByRole("heading",{name:"Private platform",exact:true}).count(),0);
    assert.equal(await reader.locator("#status").textContent(),"2 issues");
    await lane("Browser").getByRole("checkbox").check();
    assert.equal(await lane("Mobile").getByRole("checkbox").isChecked(),true);
    assert.equal(await reader.locator("#selection").textContent(),"1 selected");
    await lane("Mobile").getByRole("checkbox").uncheck();
    assert.equal(await lane("Browser").getByRole("checkbox").isChecked(),false);
    assert.equal((await request(path,"PUT",{name:"changed",query:"",layout:"list",ifRevision:(await withoutPresentation.json()).revision},process.env.BOARD_TEST_READER)).status(),403);
  } finally {
    await reader.close();
  }
  await page.getByRole("button",{name:"All issues",exact:true}).click();
};
