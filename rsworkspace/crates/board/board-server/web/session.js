// With browser sign-in the page never holds a credential: Board keeps the session behind an HttpOnly cookie.
// Without it there is no cookie, so the person pastes a bearer token that lives only in this variable.
const signInPath = "/auth/login";
// Unknown until /auth/session answers; a 404 there means this gateway has browser sign-in turned off.
let signInEnabled = true;
let token;
// Names the session whose identity this page shows; the gateway refuses requests once the cookie names another.
let sessionTag;

function signInLocation() {
  return signInPath + "?" + new URLSearchParams({return_to: location.pathname + location.search});
}

function controls() {
  return {
    identity: document.querySelector("#identity"),
    signIn: document.querySelector("#signIn"),
    signOut: document.querySelector("#signOut"),
    tokenField: document.querySelector("#tokenField"),
  };
}

function enableTokenMode() {
  signInEnabled = false;
  const {tokenField} = controls();
  if (!tokenField) return;
  tokenField.querySelector("input").required = true;
  tokenField.hidden = false;
}

/** Moves a pasted token out of the form into memory. False when token mode needs one and none was given. */
export function adoptToken() {
  if (signInEnabled) return true;
  const input = controls().tokenField?.querySelector("input");
  if (!input) return true;
  if (!input.reportValidity()) return false;
  token = input.value;
  input.value = "";
  return true;
}

export function showSignIn() {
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
  sessionTag = session.sessionTag;
  const {identity, signIn, signOut} = controls();
  identity.textContent = session.displayName || session.subject;
  identity.title = session.issuer;
  identity.hidden = false; signOut.hidden = false; signIn.hidden = true;
}

function showSessionChanged() {
  showUnavailable("Signed in again in another tab. Reload to continue.");
}

async function sessionChanged() {
  try {
    const response = await fetch("/auth/session", {credentials: "same-origin", cache: "no-store", redirect: "error"});
    return response.ok && (await response.json()).sessionTag !== sessionTag;
  } catch {
    return false;
  }
}

export async function sessionFetch(path, init = {}) {
  const headers = {...init.headers};
  if (token) headers.Authorization = "Bearer " + token;
  else if (sessionTag) headers["Board-Session"] = sessionTag;
  const response = await fetch(path, {cache: "no-store", redirect: "error", ...init, headers, credentials: "same-origin"});
  if (response.status === 401) showSignIn();
  else if (response.status === 409 && sessionTag && await sessionChanged()) showSessionChanged();
  return response;
}

export async function mountSession() {
  const {signOut} = controls();
  signOut.addEventListener("click", async () => {
    signOut.disabled = true;
    let signedOut = false;
    try {
      const response = await fetch("/auth/logout", {method: "POST", credentials: "same-origin", cache: "no-store", redirect: "error"});
      signedOut = response.ok;
    } catch {
      signedOut = false;
    }
    if (signedOut) { location.reload(); return; }
    signOut.textContent = "Sign out failed, retry";
    signOut.disabled = false;
  });
  try {
    const response = await fetch("/auth/session", {credentials: "same-origin", cache: "no-store", redirect: "error"});
    if (response.ok) showIdentity(await response.json());
    else if (response.status === 401) showSignIn();
    else if (response.status === 404) { enableTokenMode(); showSignIn(); }
    else showUnavailable("Sign-in unavailable");
  } catch {
    showUnavailable("Sign-in unavailable");
  }
}
