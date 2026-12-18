// Private, single-machine demo only. OpenBao owns all provider material.
// This helper passes bootstrap authority only to the backend's private pipe.
const { createCipheriv, createDecipheriv, randomBytes } = require('node:crypto');
const { open, readFile } = require('node:fs/promises');
const { setTimeout: delay } = require('node:timers/promises');

const address = 'http://127.0.0.1:8200/v1/';

async function requestOpenBao(path, body, token, method = 'PUT') {
  const reply = await fetch(address + path, {
    method: body ? method : 'GET',
    redirect: 'error',
    signal: AbortSignal.timeout(15000),
    headers: token ? { 'X-Vault-Token': token } : {},
    body: body && JSON.stringify(body),
  });
  if (!reply.ok) throw new Error();
  return reply.status === 204 ? undefined : reply.json();
}

async function bootstrap({ provision, envelope, wrapping, request = requestOpenBao }) {
  const { initialized } = await request('sys/init');
  if (!initialized) {
    if (!provision) throw new Error();
    // OpenBao returns the initial authority only once. Reserve both destinations first.
    await using envelopeFile = await open(envelope, 'wx', 0o600);
    await using wrappingFile = await open(wrapping, 'wx', 0o600);
    const key = randomBytes(32);
    try {
      await wrappingFile.writeFile(key);
      await wrappingFile.sync();
      const { keys, root_token } = await request('sys/init', { secret_shares: 1, secret_threshold: 1 });
      const nonce = randomBytes(12);
      const seal = createCipheriv('aes-256-gcm', key, nonce);
      const data = seal.update(
        JSON.stringify({ unseal: keys[0], admin: root_token, seed: randomBytes(32).toString('hex') }),
      );
      await envelopeFile.writeFile(Buffer.concat([nonce, data, seal.final(), seal.getAuthTag()]));
      await envelopeFile.sync();
    } finally {
      key.fill(0);
    }
  }
  const sealed = await readFile(envelope);
  const key = await readFile(wrapping);
  const decipher = createDecipheriv('aes-256-gcm', key, sealed.subarray(0, 12));
  key.fill(0);
  decipher.setAuthTag(sealed.subarray(-16));
  const state = JSON.parse(Buffer.concat([decipher.update(sealed.subarray(12, -16)), decipher.final()]));
  if ((await request('sys/seal-status')).sealed) await request('sys/unseal', { key: state.unseal });
  for (let n = 0; n < 60; n++) {
    try {
      await request('sys/health');
      break;
    } catch {
      if (n === 59) throw new Error();
      await delay(200);
    }
  }
  const mounts = await request('sys/mounts', null, state.admin);
  if (!mounts['secret/'] && !initialized) {
    await request('sys/mounts/secret', { type: 'kv', options: { version: '2' } }, state.admin, 'POST');
  } else if (mounts['secret/']?.type !== 'kv' || mounts['secret/'].options?.version !== '2') {
    throw new Error();
  }
  return { admin: state.admin, seed: state.seed };
}

async function main() {
  process.umask(0o077);
  if (process.stdout.isTTY) throw new Error();
  const authority = await bootstrap({
    provision: process.argv[2] === 'provision',
    envelope: '/var/lib/provider-demo/bootstrap',
    wrapping: '/var/lib/provider-seal/wrapping',
  });
  process.stdout.write(JSON.stringify(authority));
}

module.exports = { bootstrap };

if (require.main === module) {
  main().catch(() => {
    console.error('Unable to open the demo custody volumes. Restore the matching set before starting.');
    process.exitCode = 1;
  });
}
