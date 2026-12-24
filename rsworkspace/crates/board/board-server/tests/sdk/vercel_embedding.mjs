import assert from "node:assert/strict";
import {createRequire} from "node:module";
import {join} from "node:path";
import {pathToFileURL} from "node:url";

const resolve = createRequire(join(process.argv[2], "package.json")).resolve;
const {board} = await import(pathToFileURL(resolve("@vercel/board")));
const plain = board();
const observed = [];
const embedded = board({
  middleware: [
    async ({write, next}) => {
      observed.push(write.text);
      if (write.text === "Drop this draft") return;
      await next({text: "Reviewed: " + write.text, labels: {review: "seen"}});
    },
    async ({write, next}) => {
      observed.push(write.text);
      await next();
    },
  ],
});

await assert.rejects(embedded.post("embedding", {text: "Drop this draft", id: "drop"}));
assert.deepEqual(observed, ["Drop this draft"]);
const posted = await embedded.post("embedding", {text: "Release note", id: "accepted"});
assert.equal(posted.text, "Reviewed: Release note");
assert.equal(posted.labels.review, "seen");
assert.deepEqual(observed, ["Drop this draft", "Release note", "Reviewed: Release note"]);

const direct = await plain.post("embedding", {text: "Direct handle"});
assert.equal(direct.text, "Direct handle");
const {messages} = await plain.channel("embedding").messages();
assert.deepEqual(new Set(messages.map(message => message.text)), new Set(["Reviewed: Release note", "Direct handle"]));
assert.equal(observed.length, 3);
