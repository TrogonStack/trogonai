const {createHash} = require("node:crypto");

// The test authority resolves a session whose id is the SHA-256 of a test token to that token's caller.
const sessionId = token => createHash("sha256").update(token).digest("base64url");
const sessionTag = token => createHash("sha256").update(sessionId(token)).digest("hex").slice(0, 16);
module.exports.sessionId = sessionId;
module.exports.sessionTag = sessionTag;

// The test gateway mounts no sign-in routes, so /auth/session is answered here the way a signed-in deployment would.
// The page asks /auth/session once at start and does not ask again, so call this before the page navigates.
module.exports.signIn = async (page, token) => {
  const id = sessionId(token);
  await page.context().addCookies([{
    name: "__Host-board_session",
    value: id,
    // Chromium refuses a `__Host-` cookie scoped by an http `url`, so name the host and path instead.
    domain: new URL(process.env.BOARD_ENDPOINT).hostname,
    path: "/",
    secure: true,
    httpOnly: true,
    sameSite: "Lax",
  }]);
  await page.unroute("**/auth/session");
  await page.route("**/auth/session", route => route.fulfill({
    status: 200,
    contentType: "application/json",
    headers: {"Cache-Control": "no-store"},
    body: JSON.stringify({issuer: "https://issuer.example.invalid", subject: "test-user", sessionTag: sessionTag(token)}),
  }));
};
