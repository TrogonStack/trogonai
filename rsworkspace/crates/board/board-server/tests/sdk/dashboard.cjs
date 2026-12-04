const assert = require("node:assert/strict");

module.exports = async function verifyDashboard(page) {
  const board = process.env.BOARD_ID;
  const other = board.slice(0,-1) + (board.endsWith("0") ? "1" : "0");
  const base = process.env.BOARD_ENDPOINT + "/v1/boards/" + other;
  const headers = {authorization:"Bearer "+process.env.BOARD_TOKEN,"content-type":"application/json"};
  for (const [path,body] of [[":mutate",{createName:"Operations"}],["/issues",{channel:"ops",title:"Trace the retry"}]]) {
    const response = await fetch(base+path,{method:"POST",headers,body:JSON.stringify(body)});
    assert.ok(response.ok,"dashboard fixture returned "+response.status);
  }
  // Start with a fresh page and no board coordinate.
  await page.reload();
  await page.getByLabel("Access token").fill(process.env.BOARD_TOKEN);
  await page.getByRole("button",{name:"Open my issues"}).click();
  const dashboard = page.getByRole("dialog",{name:"My issues"});
  await dashboard.getByRole("button",{name:/Operations #1 · Trace the retry/}).waitFor();
  await dashboard.getByLabel("Inbox",{exact:true}).selectOption("ISSUE_INBOX_SCOPE_CREATED");
  await dashboard.getByLabel("Search across boards").fill("Trace the retry");
  await dashboard.getByRole("button",{name:"Find issues"}).click();
  await dashboard.getByLabel("View name").fill("Follow my retries");
  await dashboard.getByLabel("View description").fill("Retries I reported");
  await dashboard.getByLabel("View icon").fill("★");
  await dashboard.getByRole("button",{name:"Save personal view"}).click();
  const sourceButton = dashboard.getByRole("button",{name:"Follow my retries",exact:true});
  await sourceButton.waitFor();
  assert.equal(await sourceButton.getAttribute("title"),"Retries I reported");
  assert.match(await sourceButton.textContent(),/★/);
  const viewsUrl = process.env.BOARD_ENDPOINT + "/v1/dashboard/views";
  const all = async headers => (await (await page.request.get(viewsUrl,{headers})).json()).views || [];
  const original=(await all(headers)).find(v=>v.name==="Follow my retries");
  const source=viewsUrl+"/"+original.viewId;
  const update=await page.request.put(source,{headers,data:{name:original.name,query:original.query,layout:original.layout,
    inbox:original.inbox,filter:{channel:"ops"},ifRevision:original.revision}});
  assert.equal(update.status(),200);
  const latest=await update.json();
  assert.equal(latest.description,"Retries I reported");
  assert.equal(latest.icon,"★");
  const stale=await page.request.post(source+":duplicate",{headers,data:{ifRevision:original.revision,newViewId:"stale"}});
  assert.equal(stale.status(),409);
  const observer={Authorization:"Bearer "+process.env.BOARD_TEST_READER};
  assert.equal((await page.request.post(source+":duplicate",{headers:observer,
    data:{ifRevision:latest.revision,newViewId:"observer-copy"}})).status(),404);
  assert.equal((await all(observer)).length,0);
  await page.reload();
  await page.getByLabel("Access token").fill(process.env.BOARD_TOKEN);
  await page.getByRole("button",{name:"Open my issues"}).click();
  await dashboard.getByRole("button",{name:"Follow my retries"}).click();
  assert.equal(await dashboard.getByLabel("Search across boards").inputValue(),"Trace the retry");
  assert.equal(await dashboard.getByLabel("Inbox",{exact:true}).inputValue(),"ISSUE_INBOX_SCOPE_CREATED");
  await dashboard.getByRole("button",{name:"Duplicate view",exact:true}).click();
  await dashboard.getByRole("button",{name:"Copy of Follow my retries",exact:true}).waitFor();
  const copy=(await all(headers)).find(v=>v.name==="Copy of Follow my retries");
  assert.notEqual(copy.viewId,latest.viewId);
  for (const key of ["inbox","layout","query","filter","description","icon"]) assert.deepEqual(copy[key],latest[key]);
  const conflict=await page.request.post(source+":duplicate",{headers,data:{ifRevision:latest.revision,newViewId:copy.viewId}});
  assert.equal(conflict.status(),409);
  await dashboard.getByLabel("View name").fill("Retries for review");
  await dashboard.getByLabel("View description").fill("Independent copy");
  await dashboard.getByLabel("View icon").fill("✎");
  await dashboard.getByRole("button",{name:"Save personal view"}).click();
  await dashboard.getByRole("button",{name:"Retries for review",exact:true}).waitFor();
  await sourceButton.click();
  assert.equal(await dashboard.getByLabel("View description").inputValue(),"Retries I reported");
  assert.equal(await dashboard.getByLabel("View icon").inputValue(),"★");
  assert.equal((await all(headers)).find(v=>v.viewId===latest.viewId).revision,latest.revision);
  await dashboard.getByRole("button",{name:/Operations #1 · Trace the retry/}).click();
  await page.getByRole("heading",{name:"Issue #1",exact:true}).waitFor();
  assert.equal(await page.locator("#issueForm").getByLabel("Title",{exact:true}).inputValue(),"Trace the retry");
  assert.equal(await page.locator("#repository").textContent(),"Operations");
};
