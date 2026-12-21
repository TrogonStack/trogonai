import assert from "node:assert/strict";
import { signIn } from "./session.mjs";

export default async function verifyInbox(page) {
  const endpoint = process.env.BOARD_ENDPOINT;
  const suiteBoard = process.env.BOARD_ID;
  const board = suiteBoard.slice(0, -1) + (suiteBoard.endsWith("a") ? "b" : "a");
  const owner = {authorization:"Bearer " + process.env.BOARD_TOKEN, "content-type":"application/json"};
  const reader = {authorization:"Bearer " + process.env.BOARD_TEST_READER, "content-type":"application/json"};
  const base = endpoint + "/v1alpha1/boards/" + board;
  const send = async (path, method, body, headers = owner) => {
    const response = await page.request.fetch(base + path, {method, headers, data:body});
    assert.ok(response.ok(), path + " returned " + response.status());
    return response.json();
  };
  await send(":mutate", "POST", {createName:"Inbox browser"});
  await send(":mutate", "POST", {grant:{id:"inbox-browser-observer",pattern:"*",grantee:{person:"observer"},permissions:["PERMISSION_READ","PERMISSION_POST"]}});
  const issue = await send("/issues", "POST", {channel:"engineering", title:"Private inbox scenario"});
  await send("/issues/" + issue.id + "/subscription", "PUT", {subscribed:true}, reader);
  await send("/threads/" + issue.threadId + "/messages:write", "POST", {reply:{content:{markdown:"@observer please review"}}});

  const first = await page.context().browser().newPage();
  const second = await page.context().browser().newPage();
  const connect = async target => {
    await signIn(target, process.env.BOARD_TEST_READER);
    await target.goto(endpoint + "/board");
    await target.getByLabel("Board ID", {exact:true}).fill(board);
    await target.getByRole("button", {name:"Connect", exact:true}).click();
    await target.getByRole("heading", {name:"Issues", exact:true}).waitFor();
  };
  const openInbox = async target => {
    await target.getByRole("button", {name:"Inbox", exact:true}).click();
    const panel = target.getByRole("dialog", {name:"Inbox", exact:true});
    await panel.waitFor();
    return panel;
  };
  await connect(first);
  await connect(second);
  const firstInbox = await openInbox(first);
  const secondInbox = await openInbox(second);
  await firstInbox.getByRole("button", {name:/Private inbox scenario/}).waitFor({timeout:30000});
  await secondInbox.getByRole("button", {name:/Private inbox scenario/}).waitFor({timeout:30000});
  assert.match(await firstInbox.locator("#inboxSummary").textContent(), /1 unread item/);
  await firstInbox.getByRole("button", {name:"Mark read", exact:true}).click();
  await firstInbox.getByText("No unread attention.", {exact:true}).waitFor();
  await firstInbox.getByRole("button", {name:"Close", exact:true}).click();
  await second.reload();
  await connect(second);
  const reread = await openInbox(second);
  await reread.getByText("No unread attention.", {exact:true}).waitFor();
  await reread.getByRole("button", {name:"Close", exact:true}).click();

  await send("/threads/" + issue.threadId + "/messages:write", "POST", {reply:{content:{markdown:"@observer after acknowledgement"}}});
  const fresh = await openInbox(second);
  await fresh.getByRole("button", {name:/Private inbox scenario/}).waitFor();
  await send(":mutate", "POST", {revokeGrantId:"inbox-browser-observer"});
  await second.route("**/v1alpha1/boards/" + board + "/inbox", route =>
    route.fulfill({status:503, json:{message:"Inbox unavailable"}}), {times:1});
  await fresh.getByRole("button", {name:"Refresh", exact:true}).click();
  await fresh.getByText("Inbox unavailable", {exact:true}).waitFor();
  assert.equal(await fresh.locator("#inboxItems").textContent(), "");
  assert.equal(await second.locator("#attentionCount").isHidden(), true);
  await fresh.getByRole("button", {name:"Refresh", exact:true}).click();
  await fresh.getByText("No unread attention.", {exact:true}).waitFor();
  assert.equal(await fresh.getByText("Private inbox scenario", {exact:true}).count(), 0);
  await fresh.getByRole("button", {name:"Close", exact:true}).click();
  await first.close();
  await second.close();
};
