// A private, ephemeral SPIRE installation for this Compose project only.
import { execFileSync, spawn } from 'node:child_process';
import { mkdtempDisposableSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';

const nodeId = 'spiffe://provider.test/node/local';
const entries = [
  ['1000', 'gateway'],
  ['10001', 'agent/worker-a'],
  ['10002', 'agent/worker-b'],
  ['10003', 'agent/worker-c'],
  // Register last so readiness waits for the agent to sync all workloads.
  ['9999', 'readiness', '9999'],
];

const children = new Set();
let stopping = false;
function stop(code) {
  if (stopping) return;
  stopping = true;
  process.exitCode = code;
  for (const child of children) child.kill('SIGTERM');
}

function launch(binary, args, env) {
  const child = spawn(binary, ['run', '-config', binary + '.conf', ...args], {
    env,
    stdio: ['ignore', 'ignore', 'inherit'],
  });
  children.add(child);
  child.on('error', () => stop(1));
  child.on('exit', () => {
    children.delete(child);
    stop(1);
  });
}

function server(...args) {
  return execFileSync('spire-server', args, {
    timeout: 5000,
    encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'ignore'],
  });
}

async function bootstrap() {
  process.umask(0o077);
  process.on('SIGTERM', () => stop(0));
  process.on('SIGINT', () => stop(0));
  launch('spire-server', []);
  let bundle;
  for (let attempt = 0; ; attempt++) {
    if (stopping) return;
    try {
      bundle = server('bundle', 'show');
      break;
    } catch {
      if (attempt === 100) throw new Error();
      await delay(100);
    }
  }
  const trust = mkdtempDisposableSync(join(tmpdir(), 'spire-trust-'));
  process.once('exit', () => trust.remove());
  const bundlePath = join(trust.path, 'bundle.pem');
  writeFileSync(bundlePath, bundle, { flag: 'wx', mode: 0o600 });
  for (const [uid, path, gid = '1000'] of entries) {
    server(
      'entry',
      'create',
      '-parentID',
      nodeId,
      '-spiffeID',
      'spiffe://provider.test/' + path,
      '-selector',
      'unix:uid:' + uid,
      '-selector',
      'unix:gid:' + gid,
      '-jwtSVIDTTL',
      '120',
      '-jwtSVIDIncludeJTI',
    );
  }
  const { value } = JSON.parse(server('token', 'generate', '-spiffeID', nodeId, '-output', 'json'));
  if (!value) throw new Error();
  launch('spire-agent', ['-expandEnv'], {
    PATH: process.env.PATH,
    SPIRE_JOIN_TOKEN: value,
    SPIRE_TRUST_BUNDLE: bundlePath,
  });
}

bootstrap().catch(() => {
  console.error('Unable to bootstrap the provider demo identity service.');
  stop(1);
});
