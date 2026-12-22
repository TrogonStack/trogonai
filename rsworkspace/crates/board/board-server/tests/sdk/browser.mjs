import assert from "node:assert/strict";
import { signIn, loadPlaywright } from "./session.mjs";
import verifyArtifacts from "./artifacts.mjs";
import exerciseBulk from "./bulk.mjs";
import clone from "./clone.mjs";
import verifyDashboard from "./dashboard.mjs";
import verifyDeletion from "./deletion.mjs";
import { exerciseForms } from "./forms.mjs";
import hierarchy from "./hierarchy.mjs";
import verifyInbox from "./inbox.mjs";
import issueEditor from "./issue-editor.mjs";
import issueStatus from "./issue-status.mjs";
import repositoryViews from "./repository-views.mjs";
import verifySuggestions from "./suggestions.mjs";
import transfer from "./transfer.mjs";
import verifyTriageInbox from "./triage-inbox.mjs";
import verifyTriage from "./triage.mjs";
import workflow from "./workflow.mjs";

const { chromium } = await loadPlaywright();

async function tenantCatalog(page) {
  const response = await page.request.get(process.env.BOARD_ENDPOINT + "/v1alpha1/issue-definitions", {
    headers: {Authorization: "Bearer " + process.env.BOARD_TOKEN},
  });
  assert.equal(response.status(), 200);
  const { entries } = await response.json();
  const definitions = Object.fromEntries(entries.map(item => [item.name, item]));
  for (const item of entries) {
    assert.match(item.id, /^def_[0-7][0-9a-hjkmnp-tv-z]{25}$/);
    const select = item.field?.singleSelect ?? item.field?.multiSelect;
    for (const option of select?.options ?? []) assert.match(option.id, /^opt_[0-7][0-9a-hjkmnp-tv-z]{25}$/);
  }
  const option = (field, name) => {
    const {singleSelect, multiSelect} = definitions[field].field;
    return (singleSelect ?? multiSelect).options.find(item => item.name === name).id;
  };
  return {
    defect: definitions.Defect.id, feature: definitions.Feature.id,
    priority: definitions.Priority.id, effort: definitions.Effort.id,
    startDate: definitions["Start date"].id, targetDate: definitions["Target date"].id,
    urgency: definitions.Urgency.id, platforms: definitions.Platforms.id,
    highPriority: option("Priority", "High"), mediumEffort: option("Effort", "Medium"),
    urgent: option("Urgency", "High"), linux: option("Platforms", "Linux"), mac: option("Platforms", "macOS"),
  };
}

async function verify() {
  const browser = await chromium.launch({headless:true,executablePath:process.env.BOARD_TEST_CHROMIUM});
  try {
    const page = await browser.newPage();
    page.setDefaultTimeout(12000);
    // Signed in before the first load: the page asks /auth/session once at start and does not ask again.
    await signIn(page, process.env.BOARD_TOKEN);
    await page.goto(process.env.BOARD_ENDPOINT + "/board");
    const connect = async () => {
      await page.getByLabel("Board ID",{exact:true}).fill(process.env.BOARD_ID);
      await page.getByRole("button",{name:"Connect",exact:true}).click();
      await page.getByRole("heading",{name:"Issues",exact:true}).waitFor();
    };
    const ids = await tenantCatalog(page);
    await connect();
    assert.equal(await page.locator(".column").count(),7);
    await page.getByRole("button",{name:"New issue",exact:true}).click();
    await page.getByLabel("Title",{exact:true}).first().fill("Handle cache invalidation");
    await page.getByLabel("Channel",{exact:true}).fill("engineering");
    await page.getByRole("button",{name:"Create issue"}).click();
    const card = page.locator(".card").filter({hasText:"Handle cache invalidation"});
    await card.waitFor();
    await card.getByRole("combobox").selectOption("ISSUE_STATUS_TODO");
    const todo = page.locator(".column").filter({has:page.getByRole("heading",{name:/^Todo/})});
    await todo.locator(".card").waitFor();
    await todo.getByRole("checkbox",{name:"Select issue 1"}).check();
    await page.getByLabel("Move selected to").selectOption("ISSUE_STATUS_IN_PROGRESS");
    await page.getByRole("button",{name:"Apply",exact:true}).click();
    const working = page.locator(".column").filter({has:page.getByRole("heading",{name:/^In progress/})});
    await working.locator(".card").waitFor();
    const review = page.locator(".column").filter({has:page.getByRole("heading",{name:/^In review/})});
    await working.locator(".card").dragTo(review);
    await review.locator(".card").waitFor();
    await review.getByRole("button",{name:"Handle cache invalidation"}).click();
    await page.getByLabel("Shared issue type").selectOption(ids.defect);
    await page.getByLabel(/^Urgency/).selectOption(ids.urgent);
    await page.getByRole("listbox",{name:"Platforms",exact:true}).selectOption([ids.linux,ids.mac]);
    await page.getByText("Act today",{exact:true}).waitFor();
    await Promise.all([
      page.waitForResponse(response => response.request().method() === "GET" && response.url().includes("/issue-definitions?")),
      page.getByRole("button",{name:"Save shared fields"}).click()
    ]);
    assert.equal(await page.getByLabel("Shared issue type").inputValue(),ids.defect);
    assert.equal(await page.getByLabel(/^Urgency/).inputValue(),ids.urgent);
    const platforms = page.getByRole("listbox",{name:"Platforms",exact:true});
    assert.deepEqual(await platforms.locator("option:checked").allTextContents(), ["Linux","macOS"]);
    await page.getByRole("button",{name:"Clear Platforms"}).click();
    await Promise.all([
      page.waitForResponse(response => response.request().method() === "GET" && response.url().includes("/issue-definitions?")),
      page.getByRole("button",{name:"Save shared fields"}).click()
    ]);
    assert.deepEqual(await platforms.locator("option:checked").allTextContents(), []);
    await verifyArtifacts(page);
    await verifySuggestions(page);
    await page.getByLabel("Comment",{exact:true}).fill("Verified with a worker.");
    await page.getByRole("button",{name:"Post comment"}).click();
    await page.getByText("Verified with a worker.",{exact:true}).waitFor();
    await page.getByRole("button",{name:"Close",exact:true}).click();
    await page.getByLabel("Filter issues").fill("cache");
    await page.getByRole("button",{name:"Search",exact:true}).click();
    await page.getByRole("button",{name:"Save view",exact:true}).click();
    await page.getByLabel("Name",{exact:true}).fill("Cache triage");
    await page.getByRole("button",{name:"Save",exact:true}).click();
    await page.getByRole("button",{name:"Cache triage"}).waitFor();
    await page.reload(); await connect();
    await page.getByRole("button",{name:"Cache triage"}).click();
    await review.locator(".card").waitFor();
    assert.equal(await page.getByLabel("Filter issues").inputValue(),"cache");
    await page.getByRole("combobox",{name:/^Layout/}).selectOption("list");
    await page.locator(".list .card").waitFor();
    page.once("dialog",dialog => dialog.accept());
    await page.getByRole("button",{name:"Delete view"}).click();
    await page.getByRole("button",{name:"Cache triage"}).waitFor({state:"detached"});
    await exerciseBulk(page);
    await exerciseForms(page);
    await verifyTriage(page);
    await repositoryViews(page);
    await verifyDashboard(page);
    await verifyInbox(page);
    await transfer(page, ids);
    await hierarchy(page);
    await issueStatus(page);
    await issueEditor(page, ids);
    await clone(page, ids);
    await verifyDeletion(browser);
    await workflow(page);
    await verifyTriageInbox(page);
  } finally {
    await browser.close();
  }
}
verify().catch(error => {process.stderr.write(error.message.replaceAll(process.env.BOARD_TOKEN,"[credential]") + "\n"); process.exitCode = 1;});
