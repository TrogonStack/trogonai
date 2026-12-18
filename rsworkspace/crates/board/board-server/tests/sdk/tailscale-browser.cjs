const assert = require("node:assert/strict");
const {chromium} = require("playwright");

async function verify() {
  const host = new URL(process.env.BOARD_ENDPOINT).hostname;
  const browser = await chromium.launch({
    headless: true,
    executablePath: process.env.BOARD_TEST_CHROMIUM,
    args: [
      "--no-proxy-server",
      "--host-resolver-rules=MAP " + host + " " + process.env.BOARD_TEST_ADDRESS,
      "--ignore-certificate-errors-spki-list=" + process.env.BOARD_TEST_SPKI,
    ],
  });
  try {
    const page = await browser.newPage({extraHTTPHeaders: {
      "X-Forwarded-Host": host,
      "X-Forwarded-Proto": "https",
      "X-Forwarded-For": "100.64.0.1",
      "Tailscale-User-Login": "alice",
    }});
    page.setDefaultTimeout(12000);
    const prompts = [];
    page.on("request", request => {
      if (new URL(request.url()).pathname === "/auth/login") prompts.push("login");
    });
    for (const path of ["/", "/board/inspect"]) {
      await page.goto(process.env.BOARD_ENDPOINT + path);
      await page.locator("#identity").filter({hasText: "alice"}).waitFor({timeout: 10000});
      for (const control of ["#signIn", "#signOut", "#tokenField"]) {
        assert.equal(await page.locator(control).isVisible(), false);
      }
      const status = await page.evaluate(async () => {
        const {sessionFetch} = await import("/session.js");
        return (await sessionFetch("/v1/boards")).status;
      });
      assert.equal(status, 200);
      if (path === "/") {
        const board = "brd-01jd0000000000000000000001";
        const created = await page.evaluate(async id => {
          const {sessionFetch} = await import("/session.js");
          return (await sessionFetch("/v1/boards/" + id + ":mutate", {
            method: "POST",
            headers: {"Content-Type": "application/json"},
            body: JSON.stringify({createName: "Engineering"}),
          })).ok;
        }, board);
        assert.equal(created, true);
        await page.getByLabel("Board ID", {exact: true}).fill(board);
        await page.getByRole("button", {name: "Connect", exact: true}).click();
        await page.getByRole("heading", {name: "Issues", exact: true}).waitFor();
        assert.equal(await page.locator("#repository").textContent(), "Engineering");
        await page.getByRole("button", {name: "New issue", exact: true}).click();
        await page.getByLabel("Title", {exact: true}).first().fill("Review access");
        await page.getByLabel("Channel", {exact: true}).fill("engineering");
        await page.getByRole("button", {name: "Create issue"}).click();
        await page.locator(".card").filter({hasText: "Review access"}).waitFor();
      }
      assert.equal(await page.evaluate(() => document.cookie.includes("__Host-board_session")), false);
    }
    assert.deepEqual(prompts, []);
  } finally {
    await browser.close();
  }
}

verify().catch(error => { console.error(error.message); process.exitCode = 1; });
