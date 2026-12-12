import assert from 'node:assert/strict';
import { execFile } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { readFile } from 'node:fs/promises';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { promisify } from 'node:util';

import { Sandbox, SandboxWsClient, tenantId } from '../dist/index.js';
import { darwinGuest } from './darwin-target.mjs';

const env = process.env;
const exec = promisify(execFile);
const input = 'Hello, World!\n';
const expected = 'Goodbye, World!\n';
const transform = `sed 's/^Hello, World!$/Goodbye, World!/' "$1" > "$2" && cat "$2" || exit 1; printf diagnostic >&2; exit 7`;
const grantWaitMs = (Number(env.SANDBOX_DARWIN_STARTUP_SECONDS) + 60) * 1000;
const metalFixtures = env.TROGON_SANDBOX_TEST_METAL_FIXTURES;
const guest = {
  ...darwinGuest(env),
  ...(metalFixtures ? { accelerator: 'metal' } : {}),
};
const image = JSON.parse(env.SANDBOX_DARWIN_IMAGE);
const imageName =
  [image.registry, image.repository].filter(Boolean).join('/') +
  (image.tag ? `:${image.tag}` : '') +
  `@${image.digest}`;

if (process.argv[2] === 'cli') {
  const { runCli } = await import('../../sandbox-cli/dist/cli.js');
  process.exitCode = await runCli([
    'node',
    'sandbox',
    '--gateway-http',
    env.SANDBOX_GATEWAY_HTTP_URL,
    '--gateway-ws',
    env.SANDBOX_GATEWAY_WS_URL,
    '--api-key',
    env.SANDBOX_API_KEY,
    '--tenant',
    env.SANDBOX_TENANT,
    ...process.argv.slice(3),
  ]);
} else {
  await acceptance();
}

async function cli(args, status = 0) {
  const result = await exec(process.execPath, [fileURLToPath(import.meta.url), 'cli', ...args], {
    encoding: 'utf8',
    timeout: grantWaitMs,
  }).then(
    (output) => ({ ...output, status: 0 }),
    (error) => ({ stdout: error.stdout, stderr: error.stderr, status: error.code }),
  );
  assert.equal(result.status, status, `sandbox ${args[0]}: ${result.stderr}`);
  return result;
}

async function acceptance() {
  const client = await SandboxWsClient.connect({
    gatewayHttpUrl: env.SANDBOX_GATEWAY_HTTP_URL,
    gatewayWsUrl: env.SANDBOX_GATEWAY_WS_URL,
    apiKey: env.SANDBOX_API_KEY,
  });
  try {
    const snapshotMarker = '/var/tmp/restore-' + randomUUID();
    let receipt;
    const startedAt = Date.now();
    const sandbox = await Sandbox.create(client, {
      tenant: tenantId(env.SANDBOX_TENANT),
      guest,
      spec: {
        image: { kind: 'registry', reference: image },
        workspace: { empty: {} },
        working_dir: '/tmp',
        env: {},
        cpu_seconds: 60,
        memory_mib: 512,
      },
      networkPolicy: 'deny-all',
      timeoutMs: grantWaitMs,
    });
    try {
      console.log('Guest grant timing (ms)', {
        elapsed: Date.now() - startedAt,
        requestedTtl: grantWaitMs,
        remainingTtl: sandbox.deadline.getTime() - Date.now(),
      });
      assert.equal(sandbox.provider, 'darwin_vm');
      const path = '/tmp/work-' + randomUUID();
      const artifact = path + '.out';
      await sandbox.writeFiles([{ path, content: input }]);
      assert.equal(await sandbox.readFile({ path }), input);
      if (env.SANDBOX_DARWIN_FILE_OPS === 'true') {
        const stat = await client.statPath(sandbox.sandboxId, path);
        assert.equal(stat.kind, 'file');
        assert.equal(stat.size, Buffer.byteLength(input));
      }
      const command = await sandbox.runCommand({
        cmd: '/bin/sh',
        args: ['-c', transform, 'sh', path, artifact],
      });
      assert.equal(command.exitCode, 7);
      assert.equal(command.stdout(), expected);
      assert.equal(command.stderr(), 'diagnostic');
      assert.equal(await sandbox.readFile({ path: artifact }), expected);
      for (const [signal, exitCode] of [
        ['term', 143],
        ['kill', 137],
      ]) {
        const sleeping = await sandbox.runCommand({ cmd: '/bin/sh', args: ['-c', 'exec sleep 300'], detached: true });
        await sleeping.kill(signal);
        const finished = await sleeping.wait();
        assert.equal(finished.exitCode, exitCode);
        assert.equal(finished.timedOut, false);
      }
      console.log('Guest command signals passed observed SIGTERM 143 and SIGKILL 137.');
      assert.equal((await sandbox.runCommand({ cmd: '/bin/rm', args: ['-f', path, artifact] })).exitCode, 0);
      const term = await sandbox.terminal({
        cmd: ['/bin/sh', '-c', 'read word; printf "received %s\n" "$word"; exit 3'],
      });
      try {
        await term.resize(90, 30);
        await term.write('guest-work\n');
        let text = '',
          code;
        for await (const chunk of term) {
          if (chunk.type === 'data') text += Buffer.from(chunk.bytes).toString('utf8');
          if (chunk.type === 'exit') code = chunk.exitCode;
        }
        assert.match(text, /received guest-work/);
        assert.equal(code, 3);
      } finally {
        await term.close();
      }
      if (metalFixtures) {
        await sandbox.writeFiles([
          { path: '/tmp/matrix-proof', content: await readFile(join(metalFixtures, 'metal-demo')), mode: 0o700 },
          { path: '/tmp/matrix.metallib', content: await readFile(join(metalFixtures, 'demo.metallib')) },
        ]);
        const matrix = await sandbox.runCommand({ cmd: '/tmp/matrix-proof', args: ['/tmp/matrix.metallib'] });
        assert.equal(matrix.exitCode, 0, matrix.stderr());
        assert.match(matrix.stdout(), /matmul 64x64: PASS[^\n]*max_err=0\.000000/);
        await assert.rejects(sandbox.snapshot({ acceptNative: true }), { code: 'unsupported' });
      } else if (env.SANDBOX_DARWIN_COLD_SNAPSHOTS === 'true') {
        await sandbox.writeFiles([{ path: snapshotMarker, content: expected }]);
        receipt = await sandbox.snapshot({ acceptNative: true });
        assert.equal(receipt.reference.provider, 'darwin_vm');
        await sandbox.writeFiles([{ path: snapshotMarker, content: 'changed after capture' }]);
      }
    } finally {
      await client.deleteLease(sandbox.sandboxId);
    }
    if (receipt) {
      try {
        const child = await Sandbox.fromSnapshot(client, receipt, {
          tenant: tenantId(env.SANDBOX_TENANT),
          guest,
          networkPolicy: 'deny-all',
          timeoutMs: grantWaitMs,
        });
        try {
          assert.equal(await child.readFile({ path: snapshotMarker }), expected);
        } finally {
          await child.delete();
        }
      } finally {
        assert.equal(await Sandbox.deleteNativeSnapshot(client, receipt.reference), true);
      }
      assert.equal(await Sandbox.deleteNativeSnapshot(client, receipt.reference), false);
    }
    const human = JSON.parse(
      (
        await cli([
          'create',
          '--image',
          imageName,
          '--guest',
          'darwin/arm64',
          '--execution-mode',
          guest.execution_mode,
          ...(metalFixtures ? ['--accelerator', 'metal'] : []),
          '--network-policy',
          'deny-all',
          '--working-dir',
          '/tmp',
          '--json',
        ])
      ).stdout,
    );
    assert.equal(human.provider, 'darwin_vm');
    try {
      const path = '/tmp/work-' + randomUUID();
      const artifact = path + '.out';
      await cli(['exec', human.lease_id, '--', '/bin/sh', '-c', 'printf "%s" "$1" > "$2"', 'sh', input, path]);
      const output = await cli(['exec', human.lease_id, '--', '/bin/sh', '-c', transform, 'sh', path, artifact], 7);
      assert.equal(output.stdout, expected);
      assert.equal(output.stderr, 'diagnostic');
      const retrieved = await cli(['exec', human.lease_id, '--', '/bin/cat', artifact]);
      assert.equal(retrieved.stdout, expected);
      await cli(['exec', human.lease_id, '--', '/bin/rm', '-f', path, artifact]);
    } finally {
      await cli(['remove', human.lease_id]);
    }
    for (const lease of (await client.listLeases()).leases) {
      if (lease.lease_id === human.lease_id || lease.lease_id === sandbox.sandboxId) {
        assert.equal(lease.state, 'released', 'a deleted guest remained active');
      }
    }
    console.log(
      'Public SDK and CLI passed guest creation, command streams and exit status, file I/O, terminal and lease cleanup.',
    );
  } finally {
    client.close();
  }
}
