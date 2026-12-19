import assert from "node:assert/strict";
import verifyMarkdown from "./markdown.mjs";

export default async function verifyArtifacts(page) {
  const panel = page.getByRole("region", {name:"Issue artifacts"});
  let previewRequests = 0;
  await page.route("https://artifact-preview.invalid/**", route => {
    previewRequests += 1;
    return route.abort();
  });
  await panel.getByRole("button",{name:"Add artifact"}).click();
  await panel.getByLabel("Type").selectOption("ISSUE_ARTIFACT_KIND_EMBEDDED_HTML");
  await panel.getByLabel("Name").fill("Run report");
  await panel.getByLabel("Content").fill('<h2>Build finished</h2><details><summary>Verification</summary><label><input type="checkbox">Reviewed</label></details><img src="https://artifact-preview.invalid/logo"><a href="https://artifact-preview.invalid/detail">Details</a>');
  await panel.getByRole("button",{name:"Create artifact"}).click();
  await panel.getByText("Run report · HTML",{exact:true}).click();
  assert.equal(await panel.locator("iframe").count(),0);
  await panel.getByRole("button",{name:"Preview",exact:true}).click();
  const frame = panel.frameLocator("iframe");
  await frame.getByRole("heading",{name:"Build finished"}).waitFor();
  await frame.getByText("Verification",{exact:true}).click();
  await frame.getByRole("checkbox",{name:"Reviewed"}).check();
  assert.equal(await frame.getByRole("checkbox",{name:"Reviewed"}).isChecked(),true);
  assert.equal(await panel.locator("iframe").getAttribute("sandbox"), "");
  assert.equal(await frame.locator("img,a,script,form,iframe").count(), 0);
  assert.equal(previewRequests, 0);
  await panel.getByRole("button",{name:"Source",exact:true}).click();
  assert.equal(await panel.locator("iframe").count(),0);
  await panel.getByRole("button",{name:"Edit",exact:true}).click();
  await panel.getByLabel("Name").fill("Verified report");
  const scriptArtifact = [
    '<button id="add">Add one</button><output id="count">0</output>',
    '<label for="name">Display name</label><input id="name" oninput="document.getElementById(\'echo\').textContent=this.value"><output id="echo"></output>',
    '<output id="capabilities"></output>',
    '<script>const count=document.querySelector("#count"); document.getElementById("add").onclick=()=>{count.textContent=String(Number(count.textContent)+1)};',
    'document.querySelector("#capabilities").textContent=[typeof fetch,typeof window,typeof localStorage,typeof postMessage].join(",");</script>',
  ].join("");
  await panel.getByLabel("Content").fill(scriptArtifact);
  await panel.getByRole("button",{name:"Save artifact"}).click();
  await panel.getByText("Verified report · HTML",{exact:true}).click();
  assert.equal(await panel.locator("iframe").count(),0);
  assert.equal(await panel.locator("pre").textContent(),scriptArtifact);
  await panel.getByRole("button",{name:"Preview",exact:true}).click();
  await panel.getByText("Showing HTML controls. This server has script execution disabled.").waitFor();
  const fallback = panel.frameLocator("iframe");
  await fallback.getByRole("button",{name:"Add one"}).click();
  assert.equal(await fallback.getByText("0",{exact:true}).count(),1);
  assert.equal(await fallback.locator("script,[onclick],[oninput]").count(),0);
  assert.equal(await panel.locator("iframe").getAttribute("sandbox"),"");
  await panel.getByRole("button",{name:"Source",exact:true}).click();
  const link = new URL(await panel.getByRole("link",{name:"Permalink"}).getAttribute("href"));
  assert.equal(link.searchParams.get("board"),process.env.BOARD_ID);
  assert.equal(link.searchParams.get("artifact"),"1");
  await panel.getByText("Version history",{exact:true}).click();
  await panel.getByRole("button",{name:"Version 1 · Run report",exact:true}).click();
  await panel.getByRole("button",{name:"Restore this version"}).click();
  await panel.getByText("Run report · HTML",{exact:true}).click();
  await panel.getByText("Version history",{exact:true}).click();
  await panel.getByRole("button",{name:"Version 3 · Run report",exact:true}).waitFor();
  await panel.getByRole("button",{name:"Add artifact"}).click();
  await panel.getByLabel("Name").fill("Checklist");
  await panel.getByLabel("Content").fill("## Verify release\n\nUse **staging** before production.");
  await panel.getByRole("button",{name:"Create artifact"}).click();
  await panel.getByText("Checklist · Note",{exact:true}).click();
  await panel.getByRole("heading",{name:"Verify release",exact:true}).waitFor();
  assert.equal(await panel.locator(".artifact-markdown strong").textContent(),"staging");
  await panel.getByLabel("Move before artifact number").fill("1");
  await panel.getByRole("button",{name:"Move artifact"}).click();
  const rows = panel.locator("details > summary").filter({hasText:/Checklist · Note|Run report · HTML/});
  await page.waitForFunction(() => document.querySelector("#artifacts details > summary")?.textContent === "Checklist · Note");
  assert.deepEqual(await rows.allTextContents(),["Checklist · Note","Run report · HTML"]);
  await panel.getByText("Checklist · Note",{exact:true}).click();
  page.once("dialog", dialog => dialog.accept());
  await panel.getByRole("button",{name:"Delete",exact:true}).click();
  await panel.getByText("Checklist · Note",{exact:true}).waitFor({state:"detached"});
  await panel.getByText("Run report · HTML",{exact:true}).click();
  page.once("dialog", dialog => dialog.accept());
  await panel.getByRole("button",{name:"Delete",exact:true}).click();
  await panel.getByText("No artifacts yet.", {exact:true}).waitFor();
  await verifyMarkdown(panel);
  assert.equal(previewRequests, 0);
};
