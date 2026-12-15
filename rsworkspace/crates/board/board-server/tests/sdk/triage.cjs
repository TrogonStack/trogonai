const assert = require("node:assert/strict");

module.exports = async function verifyTriage(page) {
  const forms = page.locator("#issue-forms");
  await page.getByRole("button", {name: "Issue forms", exact: true}).click();
  await forms.getByRole("button", {name: "Publish form", exact: true}).click();
  await forms.getByLabel("Form ID").fill("triage-intake");
  const definition = {
    name: "Triage intake",
    channel: "eng",
    defaultTitle: "Intake report",
    labels: ["Billing"],
    elements: [
      {question: {id: "details", label: "Report details", required: true, textarea: {}}},
    ],
    triage: {
      enabled: true,
      rules: [{id: "billing", label: "Billing", reviewer: "owner"}],
    },
  };
  await forms.getByLabel("Form definition (JSON)").fill(JSON.stringify(definition));
  await forms.getByRole("button", {name: "Publish", exact: true}).click();
  await forms.getByRole("button", {name: "Triage intake", exact: true}).click();
  await forms.getByLabel("Report details", {exact: false}).fill("The invoice arrived twice.");
  await forms.getByRole("button", {name: "Create issue", exact: true}).click();
  await forms.waitFor({state: "hidden"});

  await page.getByRole("button", {name: "Triage", exact: true}).click();
  const triage = page.locator("#triage");
  const row = triage.locator(".triage-entry").filter({hasText: "Intake report"});
  await row.waitFor();
  await row.getByLabel("Triage action").selectOption("accept");
  await row.getByLabel("Classification").fill("Bug");
  await row.getByLabel("Assignee").fill("owner");
  await row.getByRole("button", {name: "Apply", exact: true}).click();
  await triage.getByLabel("Queue").selectOption("all");
  await triage.locator(".triage-entry").filter({hasText: "Intake report"})
    .getByText("Decision: accepted", {exact: false}).waitFor();
  const decided = triage.locator(".triage-entry").filter({hasText: "Intake report"});
  assert.match(await decided.textContent(), /Reviewer: owner/);
  await triage.getByRole("button", {name: "Close", exact: true}).click();
};
