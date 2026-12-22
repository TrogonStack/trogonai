import assert from "node:assert/strict";
import test from "node:test";

const identity = {
  external: true,
  issuer: "https://issuer.example.com",
  subject: "person-1",
  displayName: "Person",
  sessionTag: "session-one",
};

async function page(t, responses, {tokenInput} = {}) {
  const controls = Object.fromEntries(["identity", "signIn", "signOut", "tokenField", "connect", "workspace", "browserUnavailable"].map(id => [id, {hidden: true}]));
  let click;
  controls.signOut.addEventListener = (event, handler) => {
    assert.equal(event, "click");
    click = handler;
  };
  const navigation = [];
  globalThis.location = {pathname: "/board", search: "", assign: path => navigation.push(path)};
  globalThis.document = {querySelector: selector => controls[selector.slice(1)]};
  controls.connect.hidden = false;
  if (tokenInput) controls.tokenField.querySelector = () => tokenInput;
  const requests = [];
  t.mock.method(globalThis, "fetch", async (path, init) => {
    requests.push({path, init});
    assert.ok(responses.length, "unexpected request");
    return responses.shift();
  });
  t.after(() => {
    delete globalThis.document;
    delete globalThis.location;
  });
  const session = await import("../../web/session.js?" + encodeURIComponent(t.name));
  await session.mountSession();
  return {controls, requests, navigation, click, session};
}

test("external sessions display the verified identity, echo only the tag and sign out at the ingress", async t => {
  const {controls, requests, navigation, click, session} = await page(t, [
    Response.json(identity), Response.json({}), Response.json(identity),
  ]);
  assert.equal(controls.identity.textContent, identity.displayName);
  assert.equal(controls.identity.title, identity.issuer);
  assert.equal(controls.signIn.hidden, true);
  assert.equal(controls.tokenField.hidden, true);
  assert.equal(controls.signOut.hidden, false);
  await session.sessionFetch("/v1alpha1/boards");
  assert.deepEqual(requests[1].init.headers, {"Board-Session": identity.sessionTag});
  await click();
  assert.deepEqual(navigation, ["/oauth/logout"]);
  assert.deepEqual(requests.map(request => request.path), ["/auth/session", "/v1alpha1/boards", "/auth/session"]);
});

test("a stale tab cannot sign another external account out", async t => {
  const {controls, navigation, click} = await page(t, [
    Response.json(identity), Response.json({...identity, sessionTag: "session-two"}),
  ]);
  await click();
  assert.deepEqual(navigation, []);
  assert.equal(controls.signOut.hidden, true);
  assert.match(controls.identity.textContent, /another tab/);
});

test("an absent external session never falls back to local login or a pasted token", async t => {
  const {controls, requests, session} = await page(t, [Response.json({external: true}, {status: 401})]);
  assert.equal((await session.sessionFetch("/v1alpha1/boards")).status, 401);
  assert.equal(requests.length, 1);
  assert.equal(controls.signIn.hidden, true);
  assert.equal(controls.signOut.hidden, true);
  assert.equal(controls.tokenField.hidden, true);
  assert.match(controls.identity.textContent, /Reload/);
});

test("a rejected external session stops further API calls until reload", async t => {
  const {controls, requests, session} = await page(t, [Response.json(identity), new Response(null, {status: 401})]);
  assert.equal((await session.sessionFetch("/v1alpha1/boards")).status, 401);
  assert.equal((await session.sessionFetch("/v1alpha1/boards")).status, 401);
  assert.equal(requests.length, 2);
  assert.equal(controls.signIn.hidden, true);
  assert.equal(controls.signOut.hidden, true);
  assert.match(controls.identity.textContent, /Reload/);
});

test("another external session cannot silently switch the page to a different identity", async t => {
  const {controls, session} = await page(t, [
    Response.json(identity), new Response(null, {status: 409}), Response.json({...identity, sessionTag: "session-two"}),
  ]);
  assert.equal((await session.sessionFetch("/v1alpha1/boards")).status, 409);
  assert.match(controls.identity.textContent, /another tab/);
  assert.equal(controls.signIn.hidden, true);
});

test("direct sign-in remains available for a signed-out Board session", async t => {
  const {controls} = await page(t, [new Response(null, {status: 401})]);
  assert.equal(controls.signIn.hidden, false);
  assert.equal(controls.signIn.href, "/auth/login?return_to=%2Fboard");
  assert.equal(controls.tokenField.hidden, true);
});

test("a gateway without browser sign-in replaces the open-a-board controls with one message", async t => {
  const {controls, requests, session} = await page(t, [Response.json({}, {status: 404})]);
  assert.equal(controls.connect.hidden, true);
  assert.equal(controls.workspace.hidden, true);
  assert.equal(controls.browserUnavailable.hidden, false);
  assert.equal(controls.signIn.hidden, true);
  assert.equal(controls.tokenField.hidden, true);
  assert.equal((await session.sessionFetch("/v1/boards")).status, 401);
  assert.deepEqual(requests.map(request => request.path), ["/auth/session"]);
});

test("local token entry keeps the open-a-board controls", async t => {
  const {controls} = await page(t, [Response.json({tokenEntry: true}, {status: 404})], {tokenInput: {}});
  assert.equal(controls.connect.hidden, false);
  assert.equal(controls.browserUnavailable.hidden, true);
  assert.equal(controls.tokenField.hidden, false);
});

test("external and signed-out sessions keep the open-a-board controls", async t => {
  const external = await page(t, [Response.json(identity)]);
  assert.equal(external.controls.connect.hidden, false);
  assert.equal(external.controls.browserUnavailable.hidden, true);
});
