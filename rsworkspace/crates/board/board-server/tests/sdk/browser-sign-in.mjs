import assert from "node:assert/strict";
import { loadPlaywright } from "./session.mjs";

const { chromium } = await loadPlaywright();

// Signs in through the real /auth routes and the loopback IdP, reads a board with the session cookie, and signs out.
// Nothing here plants a cookie or answers /auth/session for Board: every credential comes from the server.
const endpoint = process.env.BOARD_ENDPOINT;
const sessionCookie = "__Host-board_session";

function attributes(setCookie) {
  const [pair, ...rest] = setCookie.split(";").map(part => part.trim());
  const named = new Map(rest.map(part => {
    const [key, value = ""] = part.split("=");
    return [key.toLowerCase(), value];
  }));
  return {pair, named};
}

// A direct request from outside the browser, carrying only what the caller names.
const direct = (path, headers = {}) => fetch(endpoint + path, {headers, redirect: "manual"});

async function verify() {
  const browser = await chromium.launch({headless: true, executablePath: process.env.BOARD_TEST_CHROMIUM});
  try {
    const context = await browser.newContext();
    const page = await context.newPage();
    page.setDefaultTimeout(12000);
    const boardPath = "/v1alpha1/boards/" + encodeURIComponent(process.env.BOARD_ID);
    const boardRequests = [];
    page.on("request", request => {
      if (new URL(request.url()).pathname.startsWith(boardPath)) boardRequests.push(request);
    });
    let callback;
    page.on("response", response => {
      if (new URL(response.url()).pathname === "/auth/callback") callback = response;
    });

    await page.goto(endpoint + "/board");
    const signIn = page.getByRole("link", {name: "Sign in", exact: true});
    await signIn.waitFor();
    assert.equal(await page.locator("#identity").isHidden(), true);

    // Through /auth/login, the IdP's authorize redirect and /auth/callback, back to the page that asked.
    const session = page.waitForResponse(response => new URL(response.url()).pathname === "/auth/session" && response.status() === 200);
    await signIn.click();
    await page.waitForURL(url => url.pathname === "/board" && url.origin === endpoint);
    const view = await (await session).json();
    assert.ok(callback, "the browser went through /auth/callback");
    assert.equal(callback.status(), 303);
    assert.equal(callback.headers()["location"], "/board");

    const identity = page.locator("#identity");
    await identity.waitFor();
    assert.equal(await identity.textContent(), process.env.BOARD_TEST_DISPLAY_NAME);
    assert.equal(await identity.getAttribute("title"), process.env.BOARD_TEST_ISSUER);
    await page.getByRole("button", {name: "Sign out", exact: true}).waitFor();
    assert.equal(await signIn.isHidden(), true);
    assert.equal(view.issuer, process.env.BOARD_TEST_ISSUER);
    assert.equal(view.displayName, process.env.BOARD_TEST_DISPLAY_NAME);
    assert.match(view.sessionTag, /^[0-9a-f]{16}$/);
    assert.equal(view.idToken, undefined);
    assert.equal(view.accessToken, undefined);

    // What the server set: a host-only __Host- cookie, Secure, HttpOnly, SameSite=Lax, Path=/.
    const setCookies = (await callback.headersArray())
      .filter(header => header.name.toLowerCase() === "set-cookie")
      .map(header => header.value);
    const issued = setCookies.map(attributes).find(({pair}) => pair.startsWith(sessionCookie + "="));
    assert.ok(issued, "the callback sets the session cookie");
    assert.equal(issued.named.has("secure"), true);
    assert.equal(issued.named.has("httponly"), true);
    assert.equal(issued.named.get("samesite"), "Lax");
    assert.equal(issued.named.get("path"), "/");
    assert.equal(issued.named.has("domain"), false);
    // The transaction cookie is spent in the same response.
    assert.ok(setCookies.some(value => value.startsWith("__Host-board_sign_in-") && /Max-Age=0/.test(value)));

    // What Chromium kept from it on http://127.0.0.1.
    const jar = await context.cookies(endpoint);
    const stored = jar.find(cookie => cookie.name === sessionCookie);
    assert.ok(stored, "Chromium keeps the Secure __Host- cookie on the loopback origin");
    assert.equal(sessionCookie + "=" + stored.value, issued.pair);
    assert.equal(stored.secure, true);
    assert.equal(stored.httpOnly, true);
    assert.equal(stored.sameSite, "Lax");
    assert.equal(stored.path, "/");
    assert.equal(stored.domain, new URL(endpoint).hostname, "host-only, no Domain attribute");
    assert.equal(jar.some(cookie => cookie.name.startsWith("__Host-board_sign_in")), false);
    // Page scripts cannot see it.
    assert.equal(await page.evaluate(() => document.cookie), "");
    const cookieHeader = sessionCookie + "=" + stored.value;

    // Connect and read the board: each request carries the cookie and the page's session tag, never a bearer.
    await page.getByLabel("Board ID", {exact: true}).fill(process.env.BOARD_ID);
    const read = page.waitForResponse(response => new URL(response.url()).pathname === boardPath && response.request().method() === "GET");
    await page.getByRole("button", {name: "Connect", exact: true}).click();
    assert.equal((await read).status(), 200);
    await page.getByRole("heading", {name: "Issues", exact: true}).waitFor();
    assert.equal(await page.locator("#repository").textContent(), process.env.BOARD_NAME);
    assert.ok(boardRequests.length > 0);
    for (const request of boardRequests) {
      const headers = await request.allHeaders();
      assert.equal(headers["board-session"], view.sessionTag, request.url());
      assert.ok((headers["cookie"] || "").split("; ").includes(cookieHeader), request.url());
      assert.equal(headers["authorization"], undefined, request.url());
    }

    // The server holds the page to its tag: the cookie with another tag is refused, with its own tag it reads.
    assert.equal((await direct(boardPath, {Cookie: cookieHeader, "Board-Session": view.sessionTag})).status, 200);
    assert.equal((await direct(boardPath, {Cookie: cookieHeader, "Board-Session": "0000000000000000"})).status, 409);
    assert.equal((await direct("/auth/session", {Cookie: cookieHeader})).status, 200);

    // Sign out. The page reloads into the signed-out state.
    const logout = page.waitForResponse(response => new URL(response.url()).pathname === "/auth/logout");
    const reloaded = page.waitForEvent("load");
    await page.getByRole("button", {name: "Sign out", exact: true}).click();
    const loggedOut = await logout;
    assert.equal(loggedOut.status(), 204);
    const logoutHeaders = await loggedOut.request().allHeaders();
    assert.equal(logoutHeaders["origin"], endpoint);
    assert.equal(logoutHeaders["board-session"], view.sessionTag);
    await reloaded;
    await signIn.waitFor();
    assert.equal(await identity.isHidden(), true);
    assert.equal(await page.getByRole("button", {name: "Sign out", exact: true}).isHidden(), true);

    // Logout deliberately sends no clearing Set-Cookie (another tab may have signed in since), so the old value
    // can stay in the jar. What must hold is that it authenticates nothing anymore.
    assert.equal((loggedOut.headers()["set-cookie"] || "").includes(sessionCookie), false);
    assert.equal((await direct("/auth/session", {Cookie: cookieHeader})).status, 401);
    assert.equal((await direct(boardPath, {Cookie: cookieHeader, "Board-Session": view.sessionTag})).status, 401);
    assert.equal((await direct(boardPath, {Cookie: cookieHeader})).status, 401);
    const after = await page.evaluate(async () => (await fetch("/auth/session", {cache: "no-store"})).status);
    assert.equal(after, 401);

    process.stdout.write(JSON.stringify({signedOutCookie: cookieHeader}) + "\n");
  } finally {
    await browser.close();
  }
}
verify().catch(error => {process.stderr.write(error.stack + "\n"); process.exitCode = 1;});
