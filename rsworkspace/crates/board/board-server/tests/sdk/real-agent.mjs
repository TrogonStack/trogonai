// Run via the real_agent_through_board integration test. Only the model
// request is held back, so status must travel over the live ACP connection.
import { execFileSync, spawn } from "node:child_process";
import { once } from "node:events";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";

const { BOARD_ENDPOINT, BOARD_ID, BOARD_THREAD_ID, BOARD_TOKEN, NATS_URL,
  BOARD_REAL_BIN_DIR: bin, BOARD_REAL_MODEL_PORT: port, BOARD_REAL_MODEL: model } = process.env;

class VerificationError extends Error {}
function check(ok, reason) {
  if (!ok) throw new VerificationError(reason);
}
check(/^http:\/\/127\.0\.0\.1:\d+$/.test(BOARD_ENDPOINT) && bin && model &&
  /^\d{1,5}$/.test(port) && Number(port) > 0 && Number(port) <= 65535, "Missing local test configuration");
const thread = BOARD_ENDPOINT + "/v1alpha1/boards/" + BOARD_ID + "/threads/" + BOARD_THREAD_ID;
async function read(path = "") {
  const response = await fetch(thread + path, {
    redirect: "error", headers: { Authorization: "Bearer " + BOARD_TOKEN }, signal: AbortSignal.timeout(8000),
  });
  check(response.ok, "Board read failed");
  return response.json();
}

const home = await mkdtemp(join(tmpdir(), "board-agent-"));
const cwd = join(home, "workspace");
const release = Promise.withResolvers();
let requested = false, modelFailure = false, answer = "";
const proxy = createServer(async (req, res) => {
  try {
    check(req.method === "POST" && req.url === "/v1/chat/completions", "Unexpected model request");
    const chunks = [];
    for await (const chunk of req) chunks.push(chunk);
    const body = JSON.parse(Buffer.concat(chunks));
    check(body.stream && JSON.stringify(body.messages).includes("BOARD_OK"), "Missing task prompt");
    requested = true;
    await release.promise;
    // Use the local server's model name without the harness provider prefix.
    const upstream = await fetch("http://127.0.0.1:" + port + req.url, {
      method: "POST", redirect: "error", headers: {"Content-Type": "application/json"},
      body: JSON.stringify({...body, model}), signal: AbortSignal.timeout(90000),
    });
    check(upstream.ok, "Local inference failed");
    res.writeHead(200, {"Content-Type": "text/event-stream"});
    const frames = [];
    for await (const chunk of upstream.body) {
      frames.push(chunk);
      res.write(chunk);
    }
    for (const line of Buffer.concat(frames).toString().split(/\r?\n/)) {
      if (!line.startsWith("data:") || line.slice(5).trim() === "[DONE]") continue;
      answer += JSON.parse(line.slice(5)).choices?.[0]?.delta?.content ?? "";
    }
    res.end();
  } catch {
    modelFailure = true;
    res.destroy();
  }
});

const children = [];
async function start(name, args, env) {
  const child = spawn(join(bin, name), args, {
    cwd, detached: true, stdio: "ignore",
    env: { PATH: process.env.PATH, HOME: home, SHELL: "/bin/sh", NATS_URL,
      NATS_TLS_DISABLED: "true", NO_PROXY: "localhost,127.0.0.1", ...env },
  });
  await once(child, "spawn");
  children.push(child);
  return child;
}

async function until(predicate, seconds = 60) {
  const deadline = Date.now() + seconds * 1000;
  while (Date.now() < deadline) {
    for (const child of children) {
      check(child.exitCode === null && child.signalCode === null, child === children[0] ? "ACP host exited" : "Worker exited");
    }
    check(!modelFailure, "Local inference failed");
    const state = await read();
    check(state.task.state !== "failed", "Board task failed");
    if (predicate(state)) return state;
    await delay(250);
  }
  throw new VerificationError("Timed out");
}

// Select only the direct agent child of the dedicated host we started.
function agentPid(host) {
  const rows = execFileSync("ps", ["-axo", "pid=,ppid=,comm="], {encoding: "utf8"}).trim().split("\n");
  const pids = rows.map(row => row.trim().split(/\s+/))
    .filter(([, parent, ...command]) => Number(parent) === host.pid && command.join(" ").endsWith("trogonai-agent"));
  check(pids.length === 1, "Expected one agent process");
  return Number(pids[0][0]);
}

let stage = "setup";
try {
  await mkdir(cwd);
  await mkdir(join(home, ".trogonai-agent"), {mode: 0o700});
  proxy.listen(0, "127.0.0.1");
  await once(proxy, "listening");
  const settings = {
    context: false, session_titles: false, permission_mode: "ask",
    provider: "local", models: {local: "local/model"},
    providers: {local: {protocol: "openai-chat-completions", auth: {type: "none"},
      base_url: "http://127.0.0.1:" + proxy.address().port + "/v1", tool_choice_mode: "send"}},
  };
  await writeFile(join(home, ".trogonai-agent/settings.json"), JSON.stringify(settings), {mode: 0o600});
  const host = await start("acp-host", [], {
    ACP_HOST_AGENT: JSON.stringify({command: join(bin, "trogonai-agent"), args: ["acp", "--model", "local/model"]}),
    TROGONAI_AGENT_DISABLE_KEYCHAIN: "1", TROGONAI_AGENT_AUTO_UPGRADE: "0",
  });
  await start("board-acp-worker", ["--channel", "work", "--cwd", cwd, "--wait", "2s"], {
    BOARD_ENDPOINT, BOARD_ID, BOARD_TOKEN,
  });
  stage = "claim and prompt";
  const {task} = await until(({task}) => requested && task.state === "claimed" && task.liveRun?.liveness === "running");
  check(task.session && task.liveRun.agent, "Missing recorded session or agent");
  const pid = agentPid(host);
  stage = "live probe";
  const live = await read("/live-run");
  check(live.verified && live.instance && live.session === task.session && live.epoch === task.lease.epoch,
    "Run identity mismatch");
  console.log("PASS Board verified the worker and open agent session during a real prompt");

  stage = "unresponsive agent";
  process.kill(pid, "SIGSTOP");
  try {
    const status = execFileSync("ps", ["-p", String(pid), "-o", "state="], {encoding: "utf8"});
    check(status.trim().startsWith("T"), "Agent did not stop");
    const stopped = await read("/live-run");
    check(stopped.verified === false && stopped.reason === "unavailable", "Stopped agent verified");
    const current = (await read()).task;
    check(current.liveRun?.liveness === "running" && current.session === task.session &&
      current.lease?.epoch === task.lease.epoch && Number(current.lease.expiresAtMs) > Date.now(), "Claim changed");
  } finally {
    if (agentPid(host) === pid) process.kill(pid, "SIGCONT");
  }
  console.log("PASS Board refused the paused agent while its claim and running report stayed current");

  stage = "resumed agent";
  const resumed = await read("/live-run");
  check(resumed.verified && resumed.instance === live.instance && resumed.session === live.session &&
    resumed.epoch === live.epoch && agentPid(host) === pid, "Session did not recover");
  console.log("PASS Board verified the same agent process and session after resume");
  stage = "inference and reply";
  release.resolve();
  const done = await until(({task}) => task.state === "completed", 100);
  check(answer.trim() && done.messages.length === 2 &&
    done.messages[1].content.markdown.trim() === answer.trim(), "Posted reply differs from model output");
  const finished = await read("/live-run");
  check(!done.task.liveRun && !finished.verified && finished.reason === "not_running", "Stale live run");
  console.log("PASS Board posted the local model output, completed the task and cleared verification");
} catch (error) {
  console.error("FAIL", stage, error instanceof VerificationError ? error.message : error.name);
  process.exitCode = 1;
} finally {
  for (const child of children.reverse()) {
    if (child.exitCode !== null || child.signalCode !== null) continue;
    const exited = once(child, "exit");
    process.kill(-child.pid, "SIGTERM");
    const timer = setTimeout(() => process.kill(-child.pid, "SIGKILL"), 3000);
    await exited;
    clearTimeout(timer);
  }
  proxy.closeAllConnections();
  proxy.close();
  await rm(home, {recursive: true, force: true});
}
