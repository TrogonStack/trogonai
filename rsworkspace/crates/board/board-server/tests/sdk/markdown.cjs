const assert = require("node:assert/strict");
const {signIn} = require("./session.cjs");

module.exports = async function verifyMarkdown(panel) {
  const original = [
    "# Release steps", "",
    "- [x] Review the runbook", "- [ ] Notify the team", "",
    "| Owner | Status |", "| --- | --- |", "| Ada | Ready |", "",
    "[Release guide](https://example.org/guide)", "",
    "![Deployment diagram](https://artifact-preview.invalid/diagram.png)", "",
    "![Release screenshot](./screen.png)", "",
    "```text", "publish --dry-run", "```", "",
    "Example markup: <button>Publish</button>.",
  ].join("\n");
  await panel.getByRole("button",{name:"Add artifact"}).click();
  await panel.getByLabel("Type").selectOption("ISSUE_ARTIFACT_KIND_PLAN");
  await panel.getByLabel("Name").fill("Release plan");
  await panel.getByLabel("Content").fill(original);
  const png = {name:"screen.png", mimeType:"image/png", buffer:Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aSeUAAAAASUVORK5CYII=", "base64")};
  await panel.getByLabel("Attach images or videos").setInputFiles(png);
  await panel.getByRole("button",{name:"Create artifact"}).click();
  await panel.getByText("Release plan · Plan",{exact:true}).click();
  const current = panel.locator(".artifact-markdown");
  await current.getByRole("heading",{name:"Release steps",exact:true}).waitFor();
  assert.ok(await current.getByRole("checkbox",{name:"Review the runbook"}).isChecked());
  assert.ok(await current.getByRole("checkbox",{name:"Notify the team"}).isDisabled());
  assert.equal(await current.getByRole("cell",{name:"Ready"}).count(),1);
  assert.equal(await current.getByRole("link",{name:"Release guide"}).getAttribute("href"),"https://example.org/guide");
  assert.equal(await current.locator("pre code").textContent(),"publish --dry-run\n");
  await current.getByText("Deployment diagram",{exact:true}).waitFor();
  assert.equal(await current.locator("button").count(),0);
  const screenshot = current.locator('img[alt="Release screenshot"][src]');
  await screenshot.evaluate(image => image.decode());
  assert.equal(await screenshot.evaluate(image => image.naturalWidth),1);
  await panel.getByRole("button",{name:"Edit",exact:true}).click();
  assert.equal(await panel.getByLabel("Content").inputValue(),original);
  await panel.getByLabel("Name").fill("Published plan");
  await panel.getByLabel("Content").fill("## Published");
  const webm = {name:"demo.webm", mimeType:"video/webm", buffer:Buffer.from("GkXfo59ChoEBQveBAULygQRC84EIQoKEd2VibUKHgQJChYECGFOAZwH/////////EU2bdKtNu4tTq4QVSalmU6yBoU27i1OrhBZUrmtTrIHNTbuMU6uEElTDZ1OsggEa7AEAAAAAAABoAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAVSalmpyrXsYMPQkBNgI1MYXZmNjMuMTYuMTAwV0GNTGF2ZjYzLjE2LjEwMBZUrmvIrgEAAAAAAAA/14EBc8WI15Y8R1mDkOCcgQAitZyDdW5kiIEAhoVWX1ZQOIOBASPjg4Q7msoA4JCwgRC6gRCagQJVsIRVuYEBElTDZ9hzc6BjwIBnyJpFo4dFTkNPREVSRIeNTGF2ZjYzLjE2LjEwMHNzsmPAi2PFiNeWPEdZg5DgZ8ihRaOHRU5DT0RFUkSHlExhdmM2My4yNC4xMDAgbGlidnB4H0O2dcLngQCjvYEAAICwAgCdASoQABAAAEcIhYWImYSIAgICdaoD+AIM/fsA/v9NEv/8SqfxKp/Eqn/xKp/9GH8MP4Yf3hA=", "base64")};
  await panel.getByLabel("Attach images or videos").setInputFiles(webm);
  await panel.getByRole("button",{name:"Save artifact"}).click();
  await panel.getByText("Published plan · Plan",{exact:true}).click();
  await current.getByRole("heading",{name:"Published"}).waitFor();
  const video = current.locator("video[controls]");
  await video.evaluate(v => v.readyState >= 1 || new Promise(resolve => v.addEventListener("loadedmetadata",resolve,{once:true})));
  assert.equal(await video.evaluate(v => v.videoWidth),16);
  await panel.getByText("Version history",{exact:true}).click();
  await panel.getByRole("button",{name:"Version 1 · Release plan",exact:true}).click();
  await panel.getByRole("heading",{name:"Release steps"}).waitFor();
  await panel.locator('img[alt="Release screenshot"][src]').evaluate(image => image.decode());
  const versionLink = await panel.getByRole("link",{name:"Version permalink",exact:true}).getAttribute("href");
  assert.equal(new URL(versionLink).searchParams.get("version"), "1");
  const page = await panel.page().context().browser().newPage();
  try {
    await signIn(page, process.env.BOARD_TOKEN);
    await page.goto(versionLink);
    await page.getByRole("button",{name:"Connect", exact:true}).click();
    await page.locator('details[open] details[open] img[alt="Release screenshot"][src]').evaluate(image => image.decode());
    await page.getByRole("button",{name:"Restore this version"}).waitFor();
  } finally {
    await page.close();
  }
  await panel.getByRole("button",{name:"Restore this version"}).click();
  await panel.getByText("Release plan · Plan",{exact:true}).click();
  await current.getByRole("heading",{name:"Release steps"}).waitFor();
  await screenshot.evaluate(image => image.decode());
  assert.equal(await current.locator("video").count(),0);
  await panel.getByRole("button",{name:"Add artifact"}).click();
  await panel.getByLabel("Type").selectOption("ISSUE_ARTIFACT_KIND_LINK");
  await panel.getByLabel("Name").fill("Team runbook");
  const reference = "https://artifact-preview.invalid/runbook";
  await panel.getByLabel("Content").fill(reference);
  await panel.getByRole("button",{name:"Create artifact"}).click();
  await panel.getByText("Team runbook · Link",{exact:true}).click();
  const link = panel.getByRole("link",{name:reference,exact:true});
  assert.equal(await link.getAttribute("href"),reference);
  assert.equal(await link.getAttribute("target"),"_blank");
};
