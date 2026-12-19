import { createHash } from "node:crypto";
import { existsSync, realpathSync } from "node:fs";
import { delimiter, join } from "node:path";
import { pathToFileURL } from "node:url";

// The test authority resolves a session whose id is the SHA-256 of a test token to that token's caller.
export const sessionId = token => createHash("sha256").update(token).digest("base64url");
export const sessionTag = token => createHash("sha256").update(sessionId(token)).digest("hex").slice(0, 16);

export async function loadPlaywright() {
  let resolved;
  try {
    resolved = import.meta.resolve("playwright");
  } catch (error) {
    if (error?.code !== "ERR_MODULE_NOT_FOUND") throw error;
    for (const directory of (process.env.NODE_PATH ?? "").split(delimiter).filter(Boolean)) {
      for (const candidate of ["index.mjs", "index.js"]) {
        const entry = join(directory, "playwright", candidate);
        if (existsSync(entry)) {
          resolved = pathToFileURL(realpathSync(entry)).href;
          break;
        }
      }
      if (resolved) break;
    }
    if (!resolved) throw error;
  }
  return import(resolved);
}

// The test gateway mounts no sign-in routes, so /auth/session is answered here the way a signed-in deployment would.
// The page asks /auth/session once at start and does not ask again, so call this before the page navigates.
export const signIn = async (page, token) => {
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
