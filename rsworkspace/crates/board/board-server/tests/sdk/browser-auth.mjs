import assert from "node:assert/strict";
import { loadPlaywright } from "./session.mjs";

const { chromium } = await loadPlaywright();

function redact(text) {
  return text
    .replace(/([?&](?:code|state|nonce|code_challenge)=)[^&\s]+/g, "$1[redacted]")
    .replace(/__Host-board_session=[^;\s]+/g, "__Host-board_session=[redacted]")
    .replace(/__Host-board_sign_in-[^=\s;]+=[^;\s]+/g, "__Host-board_sign_in-[redacted]=[redacted]");
}

async function browserSession(page) {
  return page.evaluate(async () => {
    const response = await fetch("/auth/session", {credentials: "same-origin", cache: "no-store", redirect: "error"});
    return {status: response.status, body: await response.json().catch(() => null)};
  });
}

async function verify() {
  const endpoint = process.env.BOARD_ENDPOINT;
  const board = process.env.BOARD_ID;
  const browser = await chromium.launch({headless: true, executablePath: process.env.BOARD_TEST_CHROMIUM});
  try {
    const context = await browser.newContext();
    assert.equal((await context.cookies()).length, 0, "the browser starts with cookies");
    const page = await context.newPage();
    page.setDefaultTimeout(12000);

    await page.goto(endpoint + "/board");
    const signIn = page.getByRole("link", {name: "Sign in", exact: true});
    await signIn.waitFor();
    const loginResponsePromise = page.waitForResponse(response =>
      new URL(response.url()).pathname === "/auth/login" && response.request().method() === "GET"
    );
    await Promise.all([loginResponsePromise, signIn.click()]);
    const loginResponse = await loginResponsePromise;
    assert.equal(loginResponse.status(), 303);
    assert.ok(loginResponse.headers()["location"].startsWith(process.env.BOARD_IDP_ORIGIN + "/authorize?"));

    await page.getByRole("heading", {name: "Authorize Board", exact: true}).waitFor();
    assert.equal(new URL(page.url()).origin, process.env.BOARD_IDP_ORIGIN);
    const callbackResponsePromise = page.waitForResponse(response =>
      new URL(response.url()).pathname === "/auth/callback" && response.request().method() === "GET"
    );
    await Promise.all([
        callbackResponsePromise,
        page.getByRole("button", {name: "Approve", exact: true}).click(),
    ]);
    const callbackResponse = await callbackResponsePromise;
    assert.equal(callbackResponse.status(), 303);
    assert.equal(callbackResponse.headers()["location"], "/board");

    const identity = page.locator("#identity");
    await identity.waitFor();
    assert.equal(await identity.textContent(), process.env.BOARD_EXPECT_DISPLAY_NAME);
    assert.equal(await identity.getAttribute("title"), process.env.BOARD_ISSUER);
    await page.getByRole("button", {name: "Sign out", exact: true}).waitFor();

    const sessionCookie = (await context.cookies(endpoint)).find(cookie => cookie.name === "__Host-board_session");
    assert.ok(sessionCookie, "the callback did not issue a browser session cookie");
    assert.equal(sessionCookie.httpOnly, true);
    assert.equal(sessionCookie.secure, true);
    assert.equal(sessionCookie.path, "/");

    const sessionResponse = await browserSession(page);
    assert.equal(sessionResponse.status, 200);
    const session = sessionResponse.body;
    assert.equal(session.issuer, process.env.BOARD_ISSUER);
    assert.equal(session.subject, process.env.BOARD_EXPECT_SUBJECT);
    assert.equal(session.displayName, process.env.BOARD_EXPECT_DISPLAY_NAME);
    assert.match(session.sessionTag, /^[0-9a-f]{16}$/);

    const apiRequestPromise = page.waitForRequest(request =>
      new URL(request.url()).pathname === "/v1alpha1/boards/" + encodeURIComponent(board) && request.method() === "GET"
    );
    const apiResponsePromise = page.waitForResponse(response =>
      new URL(response.url()).pathname === "/v1alpha1/boards/" + encodeURIComponent(board) &&
      response.request().method() === "GET"
    );
    await page.getByLabel("Board ID", {exact: true}).fill(board);
    await page.getByRole("button", {name: "Connect", exact: true}).click();
    const [apiRequest, apiResponse] = await Promise.all([apiRequestPromise, apiResponsePromise]);
    const apiHeaders = await apiRequest.allHeaders();
    assert.equal(apiResponse.status(), 200);
    assert.equal(apiHeaders.authorization, undefined);
    assert.equal(apiHeaders["board-session"], session.sessionTag);
    assert.ok(apiHeaders.cookie.includes("__Host-board_session="), "the API request did not use the session cookie");
    await page.getByRole("heading", {name: "Issues", exact: true}).waitFor();

    const logoutRequestPromise = page.waitForRequest(request =>
      new URL(request.url()).pathname === "/auth/logout" && request.method() === "POST"
    );
    const logoutResponsePromise = page.waitForResponse(response =>
      new URL(response.url()).pathname === "/auth/logout" && response.request().method() === "POST"
    );
    await Promise.all([
      logoutResponsePromise,
      page.getByRole("button", {name: "Sign out", exact: true}).click(),
    ]);
    const [logoutRequest, logoutResponse] = await Promise.all([logoutRequestPromise, logoutResponsePromise]);
    const logoutHeaders = await logoutRequest.allHeaders();
    assert.equal(logoutResponse.status(), 204);
    assert.equal(logoutHeaders["board-session"], session.sessionTag);
    assert.ok(logoutHeaders.cookie.includes("__Host-board_session="), "logout did not use the session cookie");

    await signIn.waitFor();
    const afterLogout = await browserSession(page);
    assert.equal(afterLogout.status, 401);

    process.stdout.write(JSON.stringify({
      loginStatus: loginResponse.status(),
      callbackStatus: callbackResponse.status(),
      logoutStatus: logoutResponse.status(),
      sessionStatus: sessionResponse.status,
      sessionAfterLogoutStatus: afterLogout.status,
      sessionTagMatches: logoutHeaders["board-session"] === session.sessionTag,
    }) + "\n");
  } finally {
    await browser.close();
  }
}

verify().catch(error => {
  process.stderr.write(redact(error.stack || error.message) + "\n");
  process.exitCode = 1;
});
