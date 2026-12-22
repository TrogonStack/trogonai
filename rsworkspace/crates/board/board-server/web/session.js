// With browser sign-in Board or its ingress keeps the session behind an HttpOnly cookie.
// Without it there is no cookie. Only a local development gateway then offers a field for pasting a bearer token,
// which lives only in this variable; any other gateway without sign-in offers no browser access (ADR 0018).
const signInPath = "/auth/login";
const signInRequired = "Browser access requires sign-in";
// Unknown until /auth/session answers; a 404 there means this gateway has browser sign-in turned off.
let signInEnabled = true;
// The ingress owns login, refresh and logout in trusted-proxy mode.
let external = false;
// Set only when that 404 says the gateway allows the local development token field.
let tokenEntry = false;
let token;
// Names the session whose identity this page shows; the gateway refuses requests once the cookie names another.
let sessionTag;
// The one lookup of /auth/session every request waits for, so none leaves the page before its tag is known.
let initialization;
const lookupAttempts = 3;
const lookupDelayMs = 300;

function signInLocation() {
  return signInPath + "?" + new URLSearchParams({return_to: location.pathname + location.search});
}

function controls() {
  return {
    identity: document.querySelector("#identity"),
    signIn: document.querySelector("#signIn"),
    signOut: document.querySelector("#signOut"),
    tokenField: document.querySelector("#tokenField"),
    connect: document.querySelector("#connect"),
    workspace: document.querySelector("#workspace"),
    unavailable: document.querySelector("#browserUnavailable"),
  };
}

function enableTokenMode() {
  signInEnabled = false;
  tokenEntry = true;
  const {tokenField} = controls();
  if (!tokenField) return;
  tokenField.querySelector("input").required = true;
  tokenField.hidden = false;
}

function disableBrowserAccess() {
  signInEnabled = false;
  showBrowserAccessOff();
}

/** Replaces every control that needs a session with one message, since none of them could work. */
function showBrowserAccessOff() {
  showUnavailable(signInRequired);
  const {connect, workspace, unavailable} = controls();
  if (connect) connect.hidden = true;
  if (workspace) workspace.hidden = true;
  if (unavailable) unavailable.hidden = false;
}

/** Moves a pasted token out of the form into memory. False when token mode needs one and none was given. */
export function adoptToken() {
  if (!tokenEntry) return true;
  const input = controls().tokenField?.querySelector("input");
  if (!input) return true;
  if (!input.reportValidity()) return false;
  token = input.value;
  input.value = "";
  return true;
}

export function showSignIn() {
  if (external) {
    sessionTag = undefined;
    showUnavailable("Your gateway manages sign-in. Reload to continue.");
    return;
  }
  const {identity, signIn, signOut} = controls();
  identity.hidden = true; signOut.hidden = true;
  if (!signInEnabled) { signIn.hidden = true; return; }
  signIn.href = signInLocation(); signIn.hidden = false;
}

function showUnavailable(message) {
  const {identity, signIn, signOut} = controls();
  identity.textContent = message; identity.title = "";
  identity.hidden = false; signIn.hidden = true; signOut.hidden = true;
}

function showIdentity(session) {
  external = session.external === true;
  sessionTag = session.sessionTag;
  const {identity, signIn, signOut} = controls();
  identity.textContent = session.displayName || session.subject;
  identity.title = session.issuer;
  identity.hidden = false; signOut.hidden = false; signIn.hidden = true;
}

function showSessionChanged() {
  showUnavailable("Signed in again in another tab. Reload to continue.");
}

function fetchSession() {
  return fetch("/auth/session", {credentials: "same-origin", cache: "no-store", redirect: "error"});
}

async function sessionChanged() {
  try {
    const response = await fetchSession();
    return response.ok && (await response.json()).sessionTag !== sessionTag;
  } catch {
    return false;
  }
}

function signedOutResponse(message = "Sign in to continue.") {
  return new Response(JSON.stringify({message}), {
    status: 401,
    headers: {"Content-Type": "application/json"},
  });
}

/** Asks /auth/session once. Resolves when the answer is final (signed in, signed out or no sign-in), rejects otherwise. */
async function lookup() {
  const response = await fetchSession();
  if (response.ok) showIdentity(await response.json());
  else if (response.status === 401) {
    external = await response.json().then(body => body?.external === true, () => false);
    showSignIn();
  }
  else if (response.status === 404) {
    // Anything but an explicit offer keeps the field hidden.
    const offered = await response.json().then(body => body?.tokenEntry === true, () => false);
    if (offered) { enableTokenMode(); showSignIn(); }
    else disableBrowserAccess();
  }
  else throw new Error("unexpected status " + response.status);
}

async function lookupWithRetries() {
  let failure;
  for (let attempt = 0; attempt < lookupAttempts; attempt++) {
    if (attempt) await new Promise(resolve => setTimeout(resolve, lookupDelayMs * attempt));
    try {
      await lookup();
      return;
    } catch (error) {
      failure = error;
    }
  }
  throw failure;
}

/** Resolves once the page knows its session tag or knows it has none. A failed lookup is tried again on the next call. */
function ready() {
  initialization ??= lookupWithRetries().catch(error => {
    initialization = undefined;
    showUnavailable("Sign-in unavailable");
    throw error;
  });
  return initialization;
}

export async function sessionFetch(path, init = {}) {
  try {
    await ready();
  } catch {
    throw new Error("Sign-in unavailable");
  }
  // Token mode with the token still sitting in the form because the lookup had not answered when it was submitted.
  if (tokenEntry && !token && controls().tokenField?.querySelector("input")?.value) adoptToken();
  // No sign-in and no token field: nothing could authenticate this request, so it never leaves the page.
  if (!signInEnabled && !tokenEntry) { showBrowserAccessOff(); return signedOutResponse(signInRequired + "."); }
  const headers = {...init.headers};
  if (token) headers.Authorization = "Bearer " + token;
  else if (sessionTag) headers["Board-Session"] = sessionTag;
  // Signed out: a cookie request without a tag would not be tied to any identity this page showed, so none is sent.
  else if (signInEnabled) { showSignIn(); return signedOutResponse(); }
  const response = await fetch(path, {cache: "no-store", redirect: "error", ...init, headers, credentials: "same-origin"});
  if (response.status === 401) showSignIn();
  else if (response.status === 409 && sessionTag && await sessionChanged()) showSessionChanged();
  return response;
}

export async function mountSession() {
  const {signOut} = controls();
  signOut.addEventListener("click", async () => {
    signOut.disabled = true;
    let outcome = "failed";
    try {
      if (external) {
        // Avoid logging a different account out from a stale tab.
        const response = await fetchSession();
        if (response.status === 401) { showSignIn(); return; }
        if (!response.ok) throw new Error("Sign-out unavailable");
        const current = await response.json();
        if (current.external !== true || !sessionTag || current.sessionTag !== sessionTag) { showSessionChanged(); return; }
        location.assign("/oauth/logout");
        return;
      }
      const headers = sessionTag ? {"Board-Session": sessionTag} : {};
      const response = await fetch("/auth/logout", {method: "POST", headers, credentials: "same-origin", cache: "no-store", redirect: "error"});
      if (response.ok) outcome = "done";
      else if (response.status === 409) outcome = "changed";
    } catch {
      outcome = "failed";
    }
    // The cookie is left in place: the revoked session answers 401, so the reload lands signed out.
    if (outcome === "done") { location.reload(); return; }
    if (outcome === "changed") { showSessionChanged(); return; }
    signOut.textContent = "Sign out failed, retry";
    signOut.disabled = false;
  });
  try {
    await ready();
  } catch {
    // ready() has already said the lookup failed; the next request tries again.
  }
}
