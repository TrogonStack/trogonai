import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { createInterface } from 'node:readline';

// The signed worker test supplies an isolated broker, tenant and short-lived local credentials.
const { SANDBOX_DARWIN_IMAGE, SANDBOX_DARWIN_MAX_MEMORY_MIB, SANDBOX_MCP_BINARY, SANDBOX_TENANT } = process.env;
const child = spawn(SANDBOX_MCP_BINARY, ['--log-level', 'error'], { stdio: ['pipe', 'pipe', 'inherit'] });
const exit = once(child, 'exit');
const lines = createInterface({ input: child.stdout })[Symbol.asyncIterator]();
const deadline = setTimeout(() => child.kill('SIGKILL'), 660_000);
let id = 0;

function send(message) {
  child.stdin.write(JSON.stringify({ jsonrpc: '2.0', ...message }) + '\n');
}

async function rpc(method, params) {
  const requestId = ++id;
  send({ id: requestId, method, params });
  for (;;) {
    const line = await lines.next();
    assert(!line.done, `stdio ended while waiting for ${method}`);
    const response = JSON.parse(line.value);
    if (response.id !== requestId) continue;
    assert(!response.error, `${method} returned a protocol error`);
    return response.result;
  }
}

async function tool(name, args) {
  const result = await rpc('tools/call', { name, arguments: args });
  assert(!result.isError, `${name} failed`);
  return result.structuredContent ?? JSON.parse(result.content.find((item) => item.type === 'text').text);
}

async function exercise(leaseId) {
  const lease = { lease_id: leaseId };
  const path = '/tmp/agent-stdio-proof';
  const content = Buffer.from([0, 128, 255, 10]);
  await tool('sandbox_write_files', { ...lease, files: [{ path, content_base64: content.toString('base64') }] });
  const read = await tool('sandbox_read_file', { ...lease, path });
  assert.deepEqual(Buffer.from(read.content_base64, 'base64'), content);
  const { stat } = await tool('sandbox_stat', { ...lease, path });
  assert.equal(stat.kind, 'file');
  assert.equal(stat.size, content.length);
  const terminal = await tool('sandbox_terminal_open', {
    ...lease,
    cols: 80,
    rows: 24,
    cwd: '/tmp',
    command: ['/bin/sh', '-c', 'read value; printf "guest:%s\\n" "$value"; read finish'],
  });
  const session = { ...lease, terminal_id: terminal.terminal_id };
  try {
    await tool('sandbox_terminal_resize', { ...session, cols: 100, rows: 32 });
    await tool('sandbox_terminal_write', { ...session, text: 'stdio-proof\r' });
    let output = '';
    const until = Date.now() + 20_000;
    while (!output.includes('guest:stdio-proof') && Date.now() < until) {
      const read = await tool('sandbox_terminal_read', { ...session, wait_ms: 2_000 });
      assert.equal(read.dropped_bytes, 0);
      assert.equal(read.missed_frames, 0);
      output += read.output;
      if (read.exited) break;
    }
    assert(output.includes('guest:stdio-proof'), 'guest shell did not acknowledge terminal input');
  } finally {
    await tool('sandbox_terminal_close', session);
  }
}

try {
  const init = await rpc('initialize', {
    protocolVersion: '2025-03-26',
    capabilities: {},
    clientInfo: { name: 'darwin-acceptance', version: '1' },
  });
  assert(init.capabilities.tools);
  send({ method: 'notifications/initialized' });
  const granted = await tool('sandbox_lease', {
    tenant: SANDBOX_TENANT,
    provider_pref: ['darwin_vm'],
    ttl_seconds: 600,
    idempotency_key: 'darwin-mcp-acceptance',
    persistent: false,
    spec: {
      image: { kind: 'registry', reference: JSON.parse(SANDBOX_DARWIN_IMAGE) },
      workspace: { empty: {} },
      platform: { guest: { os: 'darwin', architecture: 'arm64', execution_mode: 'native' } },
      network_policy: 'deny_all',
      working_dir: '/tmp',
      cpu_seconds: 60,
      memory_mib: Number(SANDBOX_DARWIN_MAX_MEMORY_MIB),
    },
  });
  assert.equal(granted.provider, 'darwin_vm');
  try {
    await exercise(granted.lease_id);
  } finally {
    await tool('sandbox_cancel', { lease_id: granted.lease_id });
  }
  console.log('MCP stdio passed lease, binary file round trip, stat, terminal and cancellation');
} finally {
  child.stdin.end();
  const stop = setTimeout(() => child.kill('SIGKILL'), 5_000);
  try {
    const [code] = await exit;
    assert.equal(code, 0, 'MCP process did not exit cleanly');
  } finally {
    clearTimeout(stop);
    clearTimeout(deadline);
  }
}
