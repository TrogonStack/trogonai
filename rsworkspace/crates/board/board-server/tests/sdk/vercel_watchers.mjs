import assert from "node:assert/strict";
import {createHash} from "node:crypto";
import {createRequire} from "node:module";
import {join} from "node:path";
import {pathToFileURL} from "node:url";

const resolve = createRequire(join(process.argv[1], "package.json")).resolve;
const {board} = await import(pathToFileURL(resolve("@vercel/board")));
const sdk = board();
const previous = await sdk.post("releases", {text: "before registering", labels: {state: "ready"}});
const watch = {review: {tail: "releases --label state=ready"}};
const registration = await sdk.register({watch});
const hash = createHash("sha256").update(JSON.stringify([["review", watch.review.tail]])).digest("hex").slice(0, 32);
assert.deepEqual(registration, {owner: "owner", url: null, watch, sync: [], hash});
assert.deepEqual(await sdk.watchers(), [registration]);
assert.deepEqual(await sdk.register({watch}), registration);
assert.deepEqual(await sdk.matches(), []);
await sdk.post("releases", {text: "ignored", labels: {state: "draft"}});

const root = await sdk.post("releases", {text: "first thread", labels: {state: "ready"}});
const reply = await sdk.reply(root.id, {text: "waits behind its root", labels: {state: "ready"}});
const other = await sdk.post("releases", {text: "separate thread", labels: {state: "ready"}});
const matches = (await Promise.all([
  sdk.matches({limit: 1}),
  sdk.matches({limit: 1}),
])).flat();
assert.deepEqual(new Set(matches.map(match => match.thread)), new Set([root.id, other.id]));
assert.equal(matches.length, 2);
const first = matches.find(match => match.thread === root.id);
const second = matches.find(match => match.thread === other.id);
assert.equal(first.event.type, "message.posted");
assert.equal(first.event.message.id, root.id);
assert.equal(second.event.message.id, other.id);
assert.equal(first.attempt, 0);
assert.equal(first.watcher, "review");
assert.ok(!matches.some(match => match.event.message.id === previous.id || match.event.message.id === reply.id));
assert.deepEqual(await sdk.ack(second.id, {lease: second.lease}), {ok: true});
assert.deepEqual(await sdk.ack(first.id, {lease: first.lease, error: "fixture retry"}), {ok: true});
assert.deepEqual(await sdk.matches(), []);
const [retry] = await sdk.matches({wait: 3, limit: 1});
assert.equal(retry.id, first.id);
assert.equal(retry.attempt, 1);
assert.ok(retry.lease !== first.lease);
await assert.rejects(sdk.ack(first.id, {lease: first.lease}), {status: 409, code: "stale_lease"});
await sdk.ack(retry.id, {lease: retry.lease});
const [next] = await sdk.matches({limit: 1});
assert.equal(next.event.message.id, reply.id);
await sdk.ack(next.id, {lease: next.lease, skip: true});
await assert.rejects(sdk.ack(next.id, {lease: next.lease}), {status: 404, code: "no_match"});

const oldRegistration = await sdk.post("releases", {text: "old registration", labels: {state: "ready"}});
const replacement = await sdk.register({watch: {urgent: {tail: 'urgent --text "please reply"'}}});
assert.deepEqual(await sdk.watchers(), [replacement]);
const current = await sdk.post("urgent", {text: "please reply today"});
const afterReplacement = await sdk.matches();
assert.deepEqual(afterReplacement.map(match => [match.watcher, match.event.message.id]), [
  ["review", oldRegistration.id],
  ["urgent", current.id],
]);
for (const match of afterReplacement) await sdk.ack(match.id, {lease: match.lease});
assert.deepEqual(await sdk.matches(), []);
