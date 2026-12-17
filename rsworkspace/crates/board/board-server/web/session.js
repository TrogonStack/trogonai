// The browser never holds a credential: Board keeps the session behind an HttpOnly cookie.
const signInPath = "/auth/login";
// Unknown until /auth/session answers; a 404 there means this gateway has browser sign-in turned off.
let signInEnabled = true;

function signInLocation() {
  return signInPath + "?" + new URLSearchParams({return_to: location.pathname + location.search});
}

function controls() {
  return {
    identity: document.querySelector("#identity"),
    signIn: document.querySelector("#signIn"),
    signOut: document.querySelector("#signOut"),
  };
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
  const {identity, signIn, signOut} = controls();
  identity.textContent = session.displayName || session.subject;
  identity.title = session.issuer;
  identity.hidden = false; signOut.hidden = false; signIn.hidden = true;
}

export async function sessionFetch(path, init = {}) {
  const response = await fetch(path, {cache: "no-store", redirect: "error", ...init, credentials: "same-origin"});
  if (response.status === 401) showSignIn();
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
    else if (response.status === 404) { signInEnabled = false; showSignIn(); }
    else showUnavailable("Sign-in unavailable");
  } catch {
    showUnavailable("Sign-in unavailable");
  }
}
