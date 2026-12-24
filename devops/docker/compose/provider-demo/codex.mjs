import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { homedir } from 'node:os';
import { join } from 'node:path';
import { Readable } from 'node:stream';

import { startBridge } from './codex-bridge.mjs';

const root = join(import.meta.dirname, '../../../..');

export async function workerRequest(worker, { body, key, signal }, onTrace) {
  const task = join(root, '.config/mise/tasks/provider-demo/responses');
  const child = spawn(task, [worker, key, '--codex'], { cwd: root, env: { ...process.env, MISE_PROJECT_ROOT: root } });
  const exited = once(child, 'close').then(
    ([code]) => code,
    () => -1,
  );
  const stop = () => child.kill();
  signal.addEventListener('abort', stop, { once: true });
  if (signal.aborted) stop();
  let status = 502;
  let diagnostics = '';
  child.stderr.setEncoding('utf8');
  child.stderr.on('data', (chunk) => {
    diagnostics = (diagnostics + chunk).slice(-1024);
    const error = /^Gateway returned HTTP ([45]\d\d)\.$/m.exec(diagnostics);
    if (error) status = Number(error[1]);
    const trace = /^Gateway trace ([0-9a-f]{16})\.$/m.exec(diagnostics);
    if (trace && onTrace) {
      onTrace(trace[1]);
      onTrace = undefined;
    }
  });
  child.stdin.on('error', stop);
  child.stdin.end(body);
  const output = child.stdout[Symbol.asyncIterator]();
  const first = await output.next();
  if (first.done) {
    await exited;
    return { status };
  }
  // A nonzero worker exit after a delta must interrupt HTTP, never synthesize a clean EOF.
  async function* events() {
    try {
      yield first.value;
      yield* output;
      if ((await exited) !== 0) throw new Error('Worker stream interrupted');
    } finally {
      stop();
    }
  }
  return { status: 200, stream: Readable.from(events(), { objectMode: false }) };
}

function config(model, baseUrl) {
  return [
    'model = ' + JSON.stringify(model),
    'model_provider = "trogonai"',
    'web_search = "disabled"',
    'cli_auth_credentials_store = "file"',
    '[features]',
    'daemon_auto_start = false',
    '[shell_environment_policy]',
    'exclude = ["TROGONAI_CODEX_BRIDGE_TOKEN"]',
    '[model_providers.trogonai]',
    'name = "TrogonAI"',
    'base_url = ' + JSON.stringify(baseUrl),
    'env_key = "TROGONAI_CODEX_BRIDGE_TOKEN"',
    'wire_api = "responses"',
    'request_max_retries = 0',
    'stream_max_retries = 0',
    'supports_websockets = false',
  ].join('\n');
}

export async function launch({ model, args, forward }) {
  // Codex refuses to install its shell helpers under the system temporary directory.
  const parent = join(homedir(), '.local', 'share', 'trogonai', 'codex');
  await mkdir(parent, { recursive: true, mode: 0o700 });
  const home = await mkdtemp(join(parent, 'run-'));
  let bridge;
  try {
    bridge = await startBridge({ model, forward });
    await writeFile(join(home, 'config.toml'), config(model, bridge.baseUrl), { mode: 0o600 });
    const env = { ...process.env, CODEX_HOME: home, TROGONAI_CODEX_BRIDGE_TOKEN: bridge.token };
    for (const name of ['OPENAI_API_KEY', 'OPENAI_BASE_URL', 'CODEX_API_KEY', 'CODEX_THREAD_ID']) delete env[name];
    env.NO_PROXY = env.no_proxy = [env.NO_PROXY, env.no_proxy, '127.0.0.1'].filter(Boolean).join(',');
    const codex = spawn('codex', args, { env, stdio: 'inherit' });
    const terminate = () => codex.kill();
    const interrupt = () => {
      if (!process.stdin.isTTY) codex.kill('SIGINT');
    };
    process.on('SIGINT', interrupt);
    process.on('SIGTERM', terminate);
    process.on('SIGHUP', terminate);
    try {
      const [code] = await once(codex, 'close');
      return code ?? 1;
    } finally {
      process.off('SIGINT', interrupt);
      process.off('SIGTERM', terminate);
      process.off('SIGHUP', terminate);
    }
  } finally {
    await bridge?.close();
    await rm(home, { recursive: true, force: true });
  }
}

if (import.meta.main) {
  const [worker, model, ...args] = process.argv.slice(2);
  if (!/^worker-[abc]$/.test(worker) || !model || !/^[a-zA-Z0-9][a-zA-Z0-9_.:/-]{0,255}$/.test(model)) {
    console.error('Usage: mise run provider-demo:codex <worker-a|worker-b|worker-c> <model> [-- <codex arguments>]');
    process.exitCode = 2;
  } else {
    if (args[0] === '--') args.shift();
    try {
      let lastTrace;
      process.exitCode = await launch({
        model,
        args,
        forward: (request) =>
          workerRequest(worker, request, (prefix) => {
            lastTrace = prefix;
          }),
      });
      if (lastTrace)
        console.error('Inspect the last gateway request with mise run provider-demo:traces -- ' + lastTrace);
    } catch {
      console.error('Unable to start Codex. Check that codex is installed and the local provider demo is running.');
      process.exitCode = 1;
    }
  }
}
