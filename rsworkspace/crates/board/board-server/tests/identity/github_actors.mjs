import assert from "node:assert/strict";
import {createRequire} from "node:module";
import {join} from "node:path";
import {pathToFileURL} from "node:url";

const resolve = createRequire(join(process.argv[1], "package.json")).resolve;
const {board} = await import(pathToFileURL(resolve("@vercel/board")));
const sdk = board();
const me = await sdk.me();
assert.equal(me.kind, "workflow");
assert.equal(me.handle, "acme/board-fixture");
assert.equal(me.actor, "github:repo:123456");
assert.equal(me.principal, me.actor);

const posted = await sdk.post("ci/workflow/result", {text: "Stock SDK workflow attribution fixture"});
const thread = await sdk.thread(posted.id);
assert.equal(thread.message.author.kind, "workflow");
assert.equal(thread.message.by.actor, me.actor);
assert.equal(thread.message.author.handle, me.handle);
assert.equal(thread.message.author.verified, true);
