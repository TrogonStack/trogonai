import assert from "node:assert/strict";
import {createRequire} from "node:module";
import {join} from "node:path";
import {pathToFileURL} from "node:url";

const resolve = createRequire(join(process.argv[1], "package.json")).resolve;
const {board} = await import(pathToFileURL(resolve("@vercel/board")));
const sdk = board();
const data = new TextEncoder().encode("A test attachment.\n");
const uploaded = await sdk.upload({data, name: "fixtures/example file.txt", type: "text/plain"});
assert.match(uploaded.id, /^[A-Za-z0-9_][A-Za-z0-9_-]{21}$/);
assert.equal(uploaded.name, "example file.txt");
assert.equal(uploaded.type, "text/plain");
assert.equal(uploaded.size, data.byteLength);

const response = await sdk.download(uploaded.id);
assert.equal(response.headers.get("content-type"), "text/plain");
assert.equal(response.headers.get("content-disposition"), "inline; filename*=UTF-8''example%20file.txt");
assert.deepEqual(new Uint8Array(await response.arrayBuffer()), data);
const largeBytes = new Uint8Array(4 * 1024 * 1024 + 1).fill(91);
const large = await sdk.upload({data: largeBytes, name: "large.bin"});
assert.equal(large.size, largeBytes.byteLength);
assert.equal(large.type, "application/octet-stream");
assert.deepEqual(new Uint8Array(await (await sdk.download(large.id)).arrayBuffer()), largeBytes);
const host = await sdk.post("files/direct", {text: "large", attachments: [large]});
assert.deepEqual(host.attachments, [large]);

const posted = await sdk.post("files", {text: "", attachments: [uploaded]});
assert.equal(posted.text, "");
assert.deepEqual(posted.attachments, [uploaded]);
assert.deepEqual((await sdk.thread(posted.id)).message.attachments, [uploaded]);
assert.deepEqual((await sdk.channel("files").messages()).messages[0].attachments, [uploaded]);
const replied = await sdk.reply(posted.id, {text: "reuse", attachments: [uploaded.id]});
assert.deepEqual(replied.attachments, [uploaded]);

await sdk.edit(posted.id, "add caption");
assert.deepEqual((await sdk.thread(posted.id)).message.attachments, [uploaded]);
await sdk.delete(posted.id);
assert.deepEqual((await sdk.thread(posted.id)).message.attachments, []);
