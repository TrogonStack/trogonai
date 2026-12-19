// Exercise the embedded dashboard against the same local journal as the checkout test.
import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { setTimeout as delay } from "node:timers/promises";

const require = createRequire(
  new URL("../../../tsworkspace/apps/console/package.json", import.meta.url),
);
const { JSDOM } = require("jsdom");
const [port, commit] = process.argv.slice(2);
assert.match(port, /^\d+$/);
const base = "http://127.0.0.1:" + port;
const { window } = new JSDOM(await (await fetch(base)).text(), {
  url: base,
  runScripts: "outside-only",
  pretendToBeVisual: true,
});
const find = (selector) => window.document.querySelector(selector);
const waitFor = async (selector) => {
  for (let i = 0; i < 100; i++) {
    if (find(selector)) return find(selector);
    await delay(100);
  }
  assert.fail(
    "Dashboard did not render " +
      selector +
      " / " +
      find("#connection").textContent +
      " / " +
      find("#scope").textContent +
      " / " +
      find("#content").textContent.slice(0, 90),
  );
};

try {
  window.fetch = (path, opts) =>
    fetch(base + path, { ...opts, signal: AbortSignal.timeout(12000) });
  window.HTMLDialogElement.prototype.showModal = function () {
    this.open = true;
  };
  window.HTMLDialogElement.prototype.close = function () {
    this.open = false;
  };
  window.eval(await (await fetch(base + "/app.js")).text());
  const row = await waitFor('[data-row="removal"]');
  assert.equal(find("#scope").textContent, "repo-test");
  assert.ok(find("#content").textContent.includes(commit));
  assert.match(find("#content").textContent, /trogon verify release/);
  assert.equal(find('.node, [data-action], [href="#runtime"], [href="#releases"]'), null);
  row.click();
  assert.ok(find("dialog").open);
  assert.match(find("dialog").textContent, /removalPreventsResume/);
  find("[data-close]").click();
  window.location.hash = "evidence";
  await waitFor('nav a[aria-current][href="#evidence"]');
  assert.match(find("#content").textContent, /BrokenRemoval.lean/);
  window.location.hash = "journal";
  await waitFor('nav a[aria-current][href="#journal"]');
  assert.ok(find("#content .event"));
} finally {
  window.close();
}
