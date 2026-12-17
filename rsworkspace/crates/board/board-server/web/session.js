// The browser never holds a credential: Board keeps the session behind an HttpOnly cookie.
const signInPath = "/auth/login";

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
  signIn.href = signInLocation(); signIn.hidden = false;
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
    try { await fetch("/auth/logout", {method: "POST", credentials: "same-origin", cache: "no-store", redirect: "error"}); }
    finally { location.reload(); }
  });
  try {
    const response = await fetch("/auth/session", {credentials: "same-origin", cache: "no-store", redirect: "error"});
    if (response.ok) showIdentity(await response.json());
    else showSignIn();
  } catch {
    showSignIn();
  }
}
