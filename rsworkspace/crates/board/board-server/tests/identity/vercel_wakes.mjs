import assert from "node:assert/strict";
import {createRequire} from "node:module";
import {join} from "node:path";
import {pathToFileURL} from "node:url";

const [packagePath, action, ...args] = process.argv.slice(1);
const resolve = createRequire(join(packagePath, "package.json")).resolve;
const {board} = await import(pathToFileURL(resolve("@vercel/board")));
const sdk = board();
const principal = "vercel:project:prj_watchfixture:preview";

if (action === "register") {
  const [path, branch, channel] = args;
  assert.equal((await sdk.discovery()).wake_by_path, true);
  const me = await sdk.me();
  assert.equal(me.principal, principal);
  assert.equal(me.actor, principal);
  assert.equal(me.kind, "deployment");

  const watch = {checks: {tail: channel}};
  const registration = await sdk.register({path, branch, watch});
  const {hash} = registration;
  assert.match(hash, /^[a-f0-9]{32}$/);
  assert.deepEqual(registration, {owner: principal, url: null, path, branch, watch, sync: [], hash});
  assert.deepEqual(await sdk.watchers(), [registration]);
  process.stdout.write(JSON.stringify(registration));
} else {
  assert.equal(action, "ack");
  const [message] = args;
  const matches = await sdk.matches({limit: 10});
  assert.equal(matches.length, 1);
  const [match] = matches;
  assert.equal(match.watcher, "checks");
  assert.equal(match.thread, message);
  assert.equal(match.event.type, "message.posted");
  assert.equal(match.event.message.id, message);
  assert.equal(match.attempt, 0);
  assert.deepEqual(await sdk.ack(match.id, {lease: match.lease}), {ok: true});
  assert.deepEqual(await sdk.matches(), []);
  process.stdout.write("null");
}
