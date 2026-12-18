const {chromium} = require("playwright");
const assert = require("node:assert/strict");
const {signIn} = require("./session.cjs");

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
    await page.getByLabel("Shared issue type").selectOption("defect");
    await page.getByLabel(/^Urgency/).selectOption("urgent");
    await page.getByRole("listbox",{name:"Platforms",exact:true}).selectOption(["linux","mac"]);
    await page.getByText("Act today",{exact:true}).waitFor();
    await Promise.all([
      page.waitForResponse(response => response.request().method() === "GET" && response.url().includes("/issue-definitions?")),
      page.getByRole("button",{name:"Save shared fields"}).click()
    ]);
    assert.equal(await page.getByLabel("Shared issue type").inputValue(),"defect");
    assert.equal(await page.getByLabel(/^Urgency/).inputValue(),"urgent");
    const platforms = page.getByRole("listbox",{name:"Platforms",exact:true});
    assert.deepEqual(await platforms.locator("option:checked").allTextContents(), ["Linux","macOS"]);
    await page.getByRole("button",{name:"Clear Platforms"}).click();
    await Promise.all([
      page.waitForResponse(response => response.request().method() === "GET" && response.url().includes("/issue-definitions?")),
      page.getByRole("button",{name:"Save shared fields"}).click()
    ]);
    assert.deepEqual(await platforms.locator("option:checked").allTextContents(), []);
    await require("./artifacts.cjs")(page);
    await require("./suggestions.cjs")(page);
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
    await require("./bulk.cjs")(page);
    await require("./forms.cjs").exerciseForms(page);
    await require("./triage.cjs")(page);
    await require("./repository-views.cjs")(page);
    await require("./dashboard.cjs")(page);
    await require("./inbox.cjs")(page);
    await require("./transfer.cjs")(page);
    await require("./hierarchy.cjs")(page);
    await require("./issue-status.cjs")(page);
    await require("./issue-editor.cjs")(page);
    await require("./clone.cjs")(page);
    await require("./deletion.cjs")(browser);
    await require("./workflow.cjs")(page);
    await require("./triage-inbox.cjs")(page);
  } finally {
    await browser.close();
  }
}
verify().catch(error => {process.stderr.write(error.message.replaceAll(process.env.BOARD_TOKEN,"[credential]") + "\n"); process.exitCode = 1;});
