import { readFile, writeFile, rename } from "node:fs/promises";
const [statePath, command, ...args] = process.argv.slice(2);
if (!statePath) throw new Error("missing fixture state path");
const stage = command;
const state = { delays: {}, failures: {}, ignoreTerm: [], ...JSON.parse(await readFile(statePath, "utf8")) };
const argument = (name) => args[args.indexOf(name) + 1];
const target = stage === "create" ? argument("--name") : stage === "ps" ? argument("--filter") : args.at(-1);
const save = async () => {
  const temporary = `${statePath}.${process.pid}.tmp`;
  await writeFile(temporary, JSON.stringify(state));
  await rename(temporary, statePath);
};
state.calls.push({ stage, target, pid: process.pid });
await save();
if (state.ignoreTerm.includes(stage)) process.on("SIGTERM", () => {});
if (state.delays[stage]) await new Promise((resolve) => setTimeout(resolve, state.delays[stage]));
if (state.failures[stage]) {
  process.stderr.write(state.failures[stage]);
  process.exit(1);
}
switch (stage) {
  case "create": {
    const id = "a".repeat(64);
    if (state.enforceUniqueName && Object.values(state.resources).some((resource) => resource.name === target)) {
      process.stderr.write("container name is already in use\n");
      process.exit(125);
    }
    state.resources[id] = { name: target, running: false, ownerLabel: args.includes("--label") ? argument("--label") : undefined };
    await save();
    if (state.delayBeforeCidMs) await new Promise((resolve) => setTimeout(resolve, state.delayBeforeCidMs));
    await writeFile(argument("--cidfile"), state.malformedCid ? "invalid-id" : state.foreignCid ? "b".repeat(64) : id);
    if (state.failAfterCid) process.exit(1);
    process.stdout.write(state.outputBytes ? "x".repeat(state.outputBytes) : state.malformedAck ? "invalid-ack" : `${id}\n`);
    break;
  }
  case "start":
    if (state.resources[target]) state.resources[target].running = true;
    await save();
    process.stdout.write(`${target}\n`);
    break;
  case "stop":
    if (state.resources[target]) state.resources[target].running = false;
    await save();
    process.stdout.write(`${target}\n`);
    break;
  case "rm":
    if (!state.keepAfterRemove) delete state.resources[target];
    await save();
    process.stdout.write(`${target}\n`);
    break;
  case "inspect":
    if (state.inspectForeignMissing) {
      process.stderr.write(`error: no such object: ${"b".repeat(64)}\n`);
      process.exit(1);
    }
    if (state.resources[target]) process.stdout.write(`${target}\n`);
    else {
      process.stderr.write(`error: no such object: ${target}\n`);
      process.exit(1);
    }
    break;
  case "ps":
    for (const [id, resource] of Object.entries(state.resources)) {
      if (`label=${resource.ownerLabel}` === target) process.stdout.write(`${id}\n`);
    }
    break;
}
