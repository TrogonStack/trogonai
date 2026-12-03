const assert = require("node:assert/strict");

module.exports = async function verifySuggestions(page) {
  const panel = page.getByRole("region", {name:"Issue suggestions"});
  async function propose(label) {
    await panel.getByText("Suggest a change", {exact:true}).click();
    await panel.getByLabel("Suggested change").selectOption("addLabel");
    await panel.getByLabel("Label name").fill(label);
    await panel.getByLabel("Rationale").fill("Release triage");
    await panel.getByLabel("Confidence").selectOption("HIGH");
    await panel.getByRole("button", {name:"Propose change"}).click();
    const row = panel.locator("article").filter({hasText:"Add label · " + label});
    await row.getByText("Release triage", {exact:true}).waitFor();
    return row;
  }
  const dismissed = await propose("deferred");
  await dismissed.getByRole("button", {name:"Dismiss"}).click();
  await dismissed.getByText(/ · dismissed · HIGH/).waitFor();
  const labels = page.locator("#issueForm").getByLabel("Labels (comma separated)",{exact:true});
  assert.equal(await labels.inputValue(),"");
  const approved = await propose("release");
  await approved.getByRole("button", {name:"Approve"}).click();
  await approved.getByText(/ · approved · HIGH/).waitFor();
  assert.equal(await labels.inputValue(),"release");
};
