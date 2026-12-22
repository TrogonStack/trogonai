import assert from "node:assert/strict";
import { signIn } from "./session.mjs";

export default async function hierarchy(page) {
  const {BOARD_ENDPOINT:endpoint, BOARD_TOKEN:token, BOARD_ID:board} = process.env;
  const remote = board.slice(0,-2) + (board.at(-2) === "0" ? "1" : "0") + board.at(-1);
  async function write(target, path, data) {
    const response = await fetch(endpoint + "/v1alpha1/boards/" + target + path, {
      method:"POST", headers:{Authorization:"Bearer " + token,"Content-Type":"application/json"},
      body:JSON.stringify(data)
    });
    assert.equal(response.ok,true,"fixture write " + path + " returned " + response.status);
    return response.json();
  }
  await write(remote,":mutate",{createName:"Hierarchy"});
  const root = await write(board,"/issues",{channel:"engineering",title:"Release train"});
  const child = await write(remote,"/issues",{channel:"planning",title:"Check the route"});
  const leaf = await write(remote,"/issues",{channel:"planning",title:"Inspect the timetable"});
  await write(remote,"/issues/" + child.id + "/relationships:change",{setParent:{parentIssueId:board + "/" + root.id}});
  await write(remote,"/issues/" + leaf.id + "/relationships:change",{setParent:{parentIssueId:child.id}});

  const closed = await write(remote,"/issues",{channel:"planning",title:"Retired timetable"});
  await write(remote,"/issues/" + closed.id + "/relationships:change",{setParent:{parentIssueId:board + "/" + root.id}});

  await write(remote,"/issues/" + closed.id + ":close",{reason:"ISSUE_CLOSE_REASON_COMPLETED"});

  const url = new URL("/board",endpoint);
  url.search = new URLSearchParams({board,issue:root.id});
  await signIn(page, token);
  await page.goto(url.href);
  await page.getByRole("button",{name:"Connect",exact:true}).click();
  const tree = page.getByRole("region",{name:"Issue hierarchy"});
  await tree.getByRole("link",{name:/Check the route/}).waitFor();
  const retired = tree.getByRole("link",{name:/Retired timetable/});
  await retired.waitFor();
  const hideClosed = tree.getByRole("checkbox",{name:"Hide closed sub-issues"});
  await hideClosed.check();
  await retired.waitFor({state:"hidden"});
  await tree.getByText("1 of 2 complete").waitFor();
  await hideClosed.uncheck();
  await retired.waitFor();
  await tree.getByRole("button",{name:/Expand.*Check the route/}).click();
  await tree.getByRole("link",{name:/Inspect the timetable/}).click();
  await page.waitForURL(at => at.searchParams.get("board") === remote && at.searchParams.get("issue") === leaf.id);
  await tree.getByRole("link",{name:/Parent.*Check the route/}).click();
  await page.waitForURL(at => at.searchParams.get("issue") === child.id);
  const parent = tree.getByRole("link",{name:/Parent.*Release train/});
  const permalink = new URL(await parent.getAttribute("href"));
  assert.equal(permalink.searchParams.get("board"), board);
  assert.equal(permalink.searchParams.get("issue"), root.id);
  await parent.click();
  await page.waitForURL(at => at.searchParams.get("board") === board && at.searchParams.get("issue") === root.id);
};
