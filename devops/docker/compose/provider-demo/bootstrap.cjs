// Private, single-machine demo only. OpenBao owns all provider material.
// This helper passes bootstrap authority only to the backend's private pipe.
const { createCipheriv, createDecipheriv, randomBytes } = require('node:crypto');
const { readFileSync, writeFileSync, existsSync } = require('node:fs');
const { setTimeout: delay } = require('node:timers/promises');

const address = 'http://127.0.0.1:8200/v1/';
const envelope = '/var/lib/provider-demo/bootstrap';
const wrapping = '/var/lib/provider-seal/wrapping';
const exclusive = { flag: 'wx', mode: 0o600, flush: true };

async function request(path, body, token, method = 'PUT') {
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

async function bootstrap() {
  process.umask(0o077);
  if (process.stdout.isTTY) throw new Error();
  const provision = process.argv[2] === 'provision';
  const { initialized } = await request('sys/init');
  if (!initialized) {
    if (!provision || existsSync(envelope) || existsSync(wrapping)) throw new Error();
    const key = randomBytes(32);
    writeFileSync(wrapping, key, exclusive);
    const { keys, root_token } = await request('sys/init', { secret_shares: 1, secret_threshold: 1 });
    const nonce = randomBytes(12);
    const seal = createCipheriv('aes-256-gcm', key, nonce);
    const data = seal.update(
      JSON.stringify({ unseal: keys[0], admin: root_token, seed: randomBytes(32).toString('hex') }),
    );
    writeFileSync(envelope, Buffer.concat([nonce, data, seal.final(), seal.getAuthTag()]), exclusive);
    key.fill(0);
  }
  const sealed = readFileSync(envelope);
  const key = readFileSync(wrapping);
  const open = createDecipheriv('aes-256-gcm', key, sealed.subarray(0, 12));
  key.fill(0);
  open.setAuthTag(sealed.subarray(-16));
  const state = JSON.parse(Buffer.concat([open.update(sealed.subarray(12, -16)), open.final()]));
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
  process.stdout.write(JSON.stringify({ admin: state.admin, seed: state.seed }));
}

bootstrap().catch(() => {
  console.error('Unable to open the demo custody volumes. Restore the matching set before starting.');
  process.exitCode = 1;
});
