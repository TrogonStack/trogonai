import { spawn } from "node:child_process";
import { once } from "node:events";
import { createServer } from "node:net";

const port = 18080;
let receivedBytes = 0;
const server = createServer(socket => {
  socket.on("data", data => { receivedBytes += data.length; });
});
server.listen(port, "127.0.0.1");
await once(server, "listening");

const env = {
  ...process.env,
  PATH: "/worker",
  TROGONAI_HOSTED_PROVIDER: JSON.stringify({ localproxy: {
    protocol: "openai-chat-completions",
    base_url: `http://127.0.0.1:${port}/v1`,
    auth: { type: "bearer", env: "TROGONAI_HOSTED_PROXY_KEY" },
    model_metadata: { sample: {} },
  } }),
  TROGONAI_HOSTED_PROXY_KEY: "preflight-test",
  TROGONAI_HOSTED_VERIFY_EGRESS: "1",
};
const child = spawn(process.execPath, ["/worker/worker-preflight.mjs"], { env });
child.stdout.pipe(process.stdout);
child.stderr.pipe(process.stderr);
const [exitCode] = await once(child, "close");
server.close();
await once(server, "close");
if (receivedBytes !== 0) {
  console.error("preflight listener received bytes");
  process.exitCode = 1;
} else {
  process.exitCode = exitCode ?? 1;
}
