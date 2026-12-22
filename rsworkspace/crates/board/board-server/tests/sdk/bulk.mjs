import assert from "node:assert/strict";

export default async function exerciseBulk(page) {
  const base = process.env.BOARD_ENDPOINT + "/v1alpha1/boards/" + process.env.BOARD_ID + "/issues";
  async function issue(method, path, data) {
    const response = await fetch(base + path, {
      method, headers: {authorization: "Bearer " + process.env.BOARD_TOKEN, "content-type": "application/json"},
      body: data && JSON.stringify(data)
    });
    assert.ok(response.ok, "fixture " + method + " returned " + response.status);
    return response.json();
  }
  const one = await issue("POST", "", {title:"Bulk release first",channel:"engineering",labels:["existing"]});
  const two = await issue("POST", "", {title:"Bulk release second",channel:"quality"});
  await page.getByLabel("Filter issues").fill("Bulk release");
  await page.getByRole("button", {name:"Search",exact:true}).click();
  const bulk = page.locator("#bulk");
  async function selectBoth() {
    for (const item of [one,two]) await page.getByRole("checkbox", {name:"Select issue " + item.number,exact:true}).check();
  }
  async function apply(action, value) {
    await bulk.getByLabel("Bulk action").selectOption(action);
    if (value) await bulk.locator('input[name="value"]').fill(value);
    await bulk.getByRole("button", {name:"Apply",exact:true}).click();
    await bulk.waitFor({state:"hidden"});
  }
  async function records() {
    return Promise.all([one,two].map(item => issue("GET","/"+item.id)));
  }
  await selectBoth();
  await issue("PATCH", "/"+two.id, {ifRevision:two.revision,patch:{body:"Edited after selection"}});
  await apply("addLabel","release");
  await page.getByRole("status").filter({hasText:"1 of 2 issues updated."}).waitFor();
  let [first,second] = await records();
  assert.deepEqual(first.labels,["existing","release"]);
  assert.deepEqual(second.labels || [],[]);
  assert.equal(second.body,"Edited after selection");
  for (const [action,value] of [["addAssignee","owner"],["milestone","Release train"]]) {
    await selectBoth(); await apply(action,value);
    await page.getByRole("status").filter({hasText:"2 of 2 issues updated."}).waitFor();
  }
  for (const row of await records()) {
    assert.deepEqual(row.assignees,["owner"]);
    assert.equal(row.milestone,"Release train");
  }
  for (const [action,value] of [["removeAssignee","owner"],["clearMilestone",null]]) {
    await selectBoth(); await apply(action,value);
  }
  await page.getByRole("checkbox", {name:"Select issue "+one.number,exact:true}).check();
  await apply("removeLabel","release");
  [first,second] = await records();
  assert.deepEqual(first.labels,["existing"]);
  for (const row of [first,second]) {
    assert.deepEqual(row.assignees || [],[]);
    assert.equal(row.milestone,undefined);
  }
  await selectBoth();
  const permissionChange = await fetch(process.env.BOARD_ENDPOINT + "/v1alpha1/boards/" + process.env.BOARD_ID + ":mutate", {
    method:"POST",
    headers:{authorization:"Bearer " + process.env.BOARD_TOKEN, "content-type":"application/json"},
    body:JSON.stringify({grant:{id:"quality-read-only",pattern:"quality",grantee:{person:"owner"},permissions:["PERMISSION_READ"]}})
  });
  assert.ok(permissionChange.ok, "fixture permission update returned " + permissionChange.status);
  await apply("addLabel","rechecked");
  await page.getByRole("status").filter({hasText:"1 of 2 issues updated."}).waitFor();
  [first,second] = await records();
  assert.deepEqual(first.labels,["existing","rechecked"]);
  assert.deepEqual(second.labels || [],[]);
  await page.getByLabel("Filter issues").fill("");
  await page.getByRole("button",{name:"Search",exact:true}).click();
};
