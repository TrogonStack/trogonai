const assert = require("node:assert/strict");
const {signIn} = require("./session.cjs");

module.exports = async function verifyDeletion(browser) {
  const reader = await browser.newPage();
  const manager = await browser.newPage();
  const endpoint = process.env.BOARD_ENDPOINT, board = process.env.BOARD_ID;
  const base = endpoint + "/v1/boards/" + board;
  const owner = {Authorization:"Bearer " + process.env.BOARD_TOKEN};
  const limited = {Authorization:"Bearer " + process.env.BOARD_TEST_READER};
  async function mutate(data) {
    const response = await manager.request.post(base + ":mutate", {headers:owner, data});
    assert.ok(response.ok(), "fixture permission update");
  }
  async function grant(id, permissions) {
    await mutate({grant:{id,pattern:"deletion",grantee:{person:"observer"},permissions}});
  }
  const created = await manager.request.post(base + "/issues", {headers:owner, data:{channel:"deletion",title:"Disposable deletion fixture"}});
  assert.ok(created.ok(), "create disposable issue");
  const issue = await created.json();
  const issueUrl = base + "/issues/" + encodeURIComponent(issue.id);
  const permalink = new URL("/board",endpoint);
  permalink.searchParams.set("board",board);
  permalink.searchParams.set("issue",issue.id);
  async function open(page, token) {
    await signIn(page, token);
    await page.goto(permalink.href);
    const access = page.waitForResponse(r => r.url().includes("/access:explain?") && r.ok());
    await page.getByRole("button",{name:"Connect",exact:true}).click();
    await access;
    await page.locator("#detail[open]").waitFor();
  }
  try {
    await mutate({grant:{id:"deletion-owner",pattern:"deletion",grantee:{person:"owner"},permissions:["PERMISSION_READ","PERMISSION_POST","PERMISSION_MANAGE"]}});
    await grant("deletion-read", ["PERMISSION_READ"]);
    await open(reader,process.env.BOARD_TEST_READER);
    assert.ok(await reader.getByRole("button",{name:"Delete issue",exact:true}).isHidden());
    await grant("deletion-manager", ["PERMISSION_MANAGE","PERMISSION_READ"]);
    await open(reader,process.env.BOARD_TEST_READER);
    await reader.getByRole("button",{name:"Delete issue",exact:true}).click();
    await reader.getByRole("button",{name:"Keep issue"}).click();
    assert.ok((await manager.request.get(issueUrl,{headers:owner})).ok(), "cancellation retains the issue");
    await reader.getByRole("button",{name:"Delete issue",exact:true}).click();
    await mutate({revokeGrantId:"deletion-manager"});
    const denied = reader.waitForResponse(r => r.request().method() === "DELETE");
    await reader.getByRole("button",{name:"Confirm deletion"}).click();
    assert.equal((await denied).status(),404);
    assert.ok((await manager.request.get(issueUrl,{headers:owner})).ok(), "a revoked manager cannot delete the issue");
    await reader.getByRole("button",{name:"Keep issue"}).click();
    assert.ok(await reader.getByRole("button",{name:"Delete issue",exact:true}).isHidden());
    await open(manager,process.env.BOARD_TOKEN);
    await manager.getByRole("button",{name:"Delete issue",exact:true}).click();
    await manager.getByRole("button",{name:"Confirm deletion"}).click();
    await manager.locator("#detail").waitFor({state:"hidden"});
    assert.equal((await manager.request.get(issueUrl,{headers:owner})).status(),404);
    const receipt = await manager.request.get(issueUrl+"/deletion",{headers:owner});
    assert.ok(receipt.ok());
    assert.equal((await receipt.json()).issueId,issue.id);
    assert.equal((await manager.request.get(issueUrl+"/deletion",{headers:limited})).status(),404);
  } finally {
    await reader.close();
    await manager.close();
  }
};
