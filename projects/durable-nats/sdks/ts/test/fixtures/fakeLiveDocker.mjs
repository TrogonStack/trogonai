import { createHash } from "node:crypto";
import { readFile, rename, writeFile } from "node:fs/promises";

const [statePath, command, ...args] = process.argv.slice(2);
if (!statePath || !command) throw new Error("missing fixture state or command");
const state = {
  containers: {},
  calls: [],
  infoOk: true,
  fail: {},
  keepAfterRemove: false,
  ...JSON.parse(await readFile(statePath, "utf8")),
};
const save = async () => {
  const temporary = `${statePath}.${process.pid}.tmp`;
  await writeFile(temporary, JSON.stringify(state));
  await rename(temporary, statePath);
};
const argument = (name) => {
  const index = args.indexOf(name);
  return index >= 0 ? args[index + 1] : undefined;
};
const labels = () => {
  const values = {};
  for (let index = 0; index < args.length; index++) {
    if (args[index] !== "--label") continue;
    const raw = args[index + 1] ?? "";
    const separator = raw.indexOf("=");
    if (separator > 0) values[raw.slice(0, separator)] = raw.slice(separator + 1);
  }
  return values;
};
const target = args.at(-1);
state.calls.push({ command, args, pid: process.pid });
await save();
if (state.fail[command]) {
  process.stderr.write(`${state.fail[command]}\n`);
  process.exit(1);
}
if (command === "info") {
  if (state.infoOk === false) {
    process.stderr.write("Cannot connect to the Docker daemon\n");
    process.exit(1);
  }
  process.stdout.write("26.0.0\n");
  process.exit(0);
}
if (command === "create") {
  const name = argument("--name");
  const cidFile = argument("--cidfile");
  if (!name || !cidFile) process.exit(2);
  if (Object.values(state.containers).some((container) => container.name === name)) {
    process.stderr.write("container name is already in use\n");
    process.exit(125);
  }
  const id = createHash("sha256").update(name).digest("hex");
  state.containers[id] = {
    id,
    name,
    labels: labels(),
    running: false,
    port: argument("-p"),
  };
  await save();
  await writeFile(cidFile, id);
  process.stdout.write(`${id}\n`);
  process.exit(0);
}
const container =
  state.containers[target] ??
  Object.values(state.containers).find((entry) => entry.name === target);
if (command === "ps") {
  const filter = argument("--filter") ?? "";
  const match = /^label=([^=]+)=(.*)$/.exec(filter);
  for (const entry of Object.values(state.containers)) {
    if (match && entry.labels[match[1]] === match[2]) process.stdout.write(`${entry.id}\n`);
  }
  process.exit(0);
}
if (!container) {
  process.stderr.write(`Error: No such object: ${target}\n`);
  process.exit(1);
}
if (command === "start") {
  container.running = true;
  await save();
  process.stdout.write(`${container.id}\n`);
} else if (command === "stop") {
  container.running = false;
  await save();
  process.stdout.write(`${container.id}\n`);
} else if (command === "rm") {
  if (!state.keepAfterRemove) delete state.containers[container.id];
  await save();
  process.stdout.write(`${container.id}\n`);
} else if (command === "inspect") {
  const format = argument("--format") ?? "";
  if (format.includes("{{.Name}}")) {
    const labelKey = /index \.Config\.Labels "([^"]+)"/.exec(format)?.[1] ?? "";
    process.stdout.write(
      `${container.id}\t/${container.name}\t${container.labels[labelKey] ?? ""}\n`,
    );
  } else {
    process.stdout.write(`${container.id}\n`);
  }
} else if (command === "logs") {
  process.stdout.write("Server is ready\n");
} else {
  process.stderr.write(`unsupported command: ${command}\n`);
  process.exit(2);
}
