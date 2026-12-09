import assert from "node:assert/strict";
import {createHash} from "node:crypto";
import {createRequire} from "node:module";
import {join} from "node:path";
import {pathToFileURL} from "node:url";

const [packagePath, channel, key] = process.argv.slice(1);
const resolve = createRequire(join(packagePath, "package.json")).resolve;
const {board} = await import(pathToFileURL(resolve("@vercel/board")));
const connector = board();

async function asBoardWriter(run) {
  const connectorToken = process.env.BOARD_TOKEN;
  try {
    process.env.BOARD_TOKEN = process.env.BOARD_TEST_WRITER_TOKEN;
    return await run(board());
  } finally {
    process.env.BOARD_TOKEN = connectorToken;
  }
}

const slackChannel = `${key}:C012345`;
const slackThread = `${slackChannel}:1730000000.000001`;
const author = {id: `${key}:user:U012345`, handle: "slack-user", name: "Slack User", avatar: null, isBot: false};
const source = {key, channel: slackChannel, thread: slackThread};
const importPost = (message, text) => ({
  op: "post", from: key, author, source, text, id: `sdk-${message}`,
  origin: {channel: slackChannel, thread: slackThread, message, subthread: null, context: null},
});
const rootStamp = "1730000000.000001";
const {message: root} = await connector.syncImport({
  ...importPost(rootStamp, "From Slack through the stock SDK"), channel,
});
assert.ok(root);
assert.deepEqual(await connector.syncFind({thread: slackThread, message: rootStamp}), {thread: root, message: root});

const sync = [{key, platform: "slack"}];
const registration = await connector.register({watch: {}, sync});
assert.deepEqual(registration.sync, sync);
const canonical = [["sync", [[key, "slack"]]]];
assert.equal(registration.hash, createHash("sha256").update(JSON.stringify(canonical)).digest("hex").slice(0, 32));
assert.deepEqual(await connector.watchers(), [registration]);

const replyStamp = "1730000000.000002";
const imported = await connector.syncImport({...importPost(replyStamp, "Slack reply"), re: root});
assert.ok(imported.message && imported.message !== root);
assert.deepEqual(await connector.syncFind({thread: slackThread, message: replyStamp}), {thread: root, message: imported.message});
const boardReply = await asBoardWriter((writer) =>
  writer.reply(root, {text: "Reply from Board", noSync: false})
);
const echoes = await connector.matches({wait: 2});
assert.equal(echoes.length, 1);
const [echo] = echoes;
assert.equal(echo.watcher, "@sync");
assert.equal(echo.event.message.id, imported.message);
assert.equal(echo.event.message.from, key);
await connector.ack(echo.id, {lease: echo.lease});
const matches = await connector.matches({wait: 2});
assert.equal(matches.length, 1);
const [match] = matches;
assert.equal(match.watcher, "@sync");
assert.equal(match.thread, root);
assert.equal(match.event.type, "message.posted");
assert.equal(match.event.message.id, boardReply.id);
assert.equal(match.event.payload.noSync, false);

assert.deepEqual(await connector.syncThread(root), {
  thread: root, root, channel, targets: [slackThread], external: {[slackThread]: slackThread},
});
assert.deepEqual(await connector.syncCopies([boardReply.id]), {[boardReply.id]: {}});
const external = {thread: slackThread, message: "1730000001.000001"};
assert.deepEqual(await connector.syncReceipt({kind: "message", message: boardReply.id, target: slackThread, external}), {ok: true});
assert.deepEqual(await connector.syncCopies([boardReply.id]), {[boardReply.id]: {[slackThread]: external}});
assert.deepEqual(await connector.ack(match.id, {lease: match.lease}), {ok: true});
assert.deepEqual(await connector.matches(), []);

const claim = await asBoardWriter(async (writer) => {
  await writer.tasks.create({re: root});
  return writer.tasks.claim(root, {lease: 60});
});
const editedText = "Slack edited a Board task";
assert.equal((await connector.syncImport({
  op: "edit", from: key, author, origin: {thread: slackThread, message: rootStamp},
  source, text: editedText,
})).message, root);
const edited = (await connector.thread(root)).message;
assert.equal(edited.text, editedText);
assert.equal(edited.task.state, "blocked");
assert.equal(edited.task.blocked.kind, "edited");
await asBoardWriter(() => assert.rejects(
  claim.complete(),
  (error) => error.status === 409 && error.code === "claim_lost"
));
