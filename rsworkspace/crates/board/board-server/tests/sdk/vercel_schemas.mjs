import assert from "node:assert/strict";
import {createRequire} from "node:module";
import {join} from "node:path";
import {pathToFileURL} from "node:url";

const resolve = createRequire(join(process.argv[1], "package.json")).resolve;
const {board} = await import(pathToFileURL(resolve("@vercel/board")));
const sdk = board();
const initial = await sdk.schemas();
assert.deepEqual(initial.map(schema => schema.id), ["git-commit@1", "vercel-deployment@1"]);
assert.deepEqual(await sdk.schema("git-commit@1"), initial[0]);

const definition = {
  name: "rollout",
  version: 1,
  description: "A rollout record",
  schema: {
    type: "object",
    properties: {stage: {enum: ["staging", "production"]}},
    required: ["stage"],
    additionalProperties: false,
  },
};
const made = await sdk.createSchema(definition);
assert.equal(made.created, true);
assert.equal(made.schema.id, "rollout@1");
assert.equal(made.schema.by, "owner");
assert.equal(made.schema.builtIn, false);
assert.ok(Number.isFinite(Date.parse(made.schema.at)));
assert.deepEqual(made.schema.schema, definition.schema);
assert.deepEqual(await sdk.schema(made.schema.id), made.schema);
assert.deepEqual(await sdk.createSchema(definition), {created: false, schema: made.schema});
assert.deepEqual(await sdk.schemas(), [...initial, made.schema]);
await assert.rejects(
  sdk.createSchema({...definition, description: "Changed"}),
  {status: 409, code: "schema_immutable"},
);

const channel = "releases";
const asBlock = (id, body) => "~~~json#" + id + "\n" + body + "\n~~~";
const release = asBlock("rollout@1", '{"stage":"production"}');
const staging = asBlock("rollout@1", '{"stage":"staging"}');
const mismatch = asBlock("rollout@1", '{"stage":"preview"}');
const unknown = asBlock("absent@1", "{}");
const releaseBlocks = [{schema: "rollout", version: 1, data: {stage: "production"}}];
const stagingBlocks = [{schema: "rollout", version: 1, data: {stage: "staging"}}];

await assert.rejects(
  sdk.post(channel, {text: mismatch, id: "block-write"}),
  {status: 400, code: "invalid_block"},
);
await assert.rejects(sdk.post(channel, asBlock("rollout@1", "[]")), {status: 400, code: "invalid_block"});
await assert.rejects(sdk.post(channel, unknown), {status: 400, code: "schema_not_found"});

const root = await sdk.post(channel, {text: release, id: "block-write"});
assert.equal(root.text, release);
assert.deepEqual(root.blocks, releaseBlocks);
assert.deepEqual((await sdk.posted("block-write")).blocks, releaseBlocks);
assert.equal((await sdk.post(channel, {text: release, id: "block-write"})).id, root.id);
const reply = await sdk.reply(root.id, {text: staging});
assert.deepEqual(reply.blocks, stagingBlocks);

await assert.rejects(sdk.edit(root.id, mismatch), {status: 400, code: "invalid_block"});
assert.deepEqual((await sdk.thread(root.id)).message.blocks, releaseBlocks);
assert.deepEqual(await sdk.edit(root.id, staging), {ok: true});
const thread = await sdk.thread(root.id);
assert.equal(thread.message.text, staging);
assert.deepEqual(thread.message.blocks, stagingBlocks);
assert.deepEqual(thread.replies[0].blocks, stagingBlocks);

const shown = await sdk.post(channel, "~~~~\n" + mismatch + "\n~~~~");
assert.deepEqual(shown.blocks, []);
const timeline = await sdk.channel(channel).messages();
assert.deepEqual(timeline.messages.map(message => message.blocks), [stagingBlocks, stagingBlocks, []]);
const summaries = await sdk.threads({channel});
const summary = summaries.threads.find(item => item.message.id === root.id);
assert.deepEqual(summary?.message.blocks, stagingBlocks);
assert.deepEqual(summary?.last.blocks, stagingBlocks);
