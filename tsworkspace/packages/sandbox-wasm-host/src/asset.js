import { sha256 } from './digest.js';

function verify(bytes, reference) {
  return sha256(bytes).then((digest) => {
    const hex = Array.from(digest, (byte) => byte.toString(16).padStart(2, '0')).join('');
    return hex === reference.sha256;
  });
}

export async function resolveAsset(input) {
  if (input instanceof Blob) return input;
  if (
    !input ||
    !/^[0-9a-f]{64}$/.test(input.sha256) ||
    !Number.isSafeInteger(input.byteLength) ||
    input.byteLength <= 0 ||
    input.byteLength > 0x7fffffff
  ) {
    throw new TypeError('Invalid pinned asset reference');
  }
  const url = new URL(input.url, globalThis.location?.href);
  const loopback = ['localhost', '127.0.0.1', '[::1]'].includes(url.hostname);
  if ((url.protocol !== 'https:' && !(loopback && url.protocol === 'http:')) || url.username || url.password) {
    throw new TypeError('Pinned asset requires HTTPS or a loopback URL');
  }
  if (!navigator.storage?.getDirectory) throw new Error('Origin-private storage is unavailable');
  if (navigator.locks) {
    return navigator.locks.request('trogon-sandbox-assets-v1/' + input.sha256, () => resolvePinned(input, url, true));
  }
  return resolvePinned(input, url, false);
}

async function resolvePinned(input, url, exclusive) {
  const root = await navigator.storage.getDirectory();
  const directory = await root.getDirectoryHandle('trogon-sandbox-assets-v1', { create: true });
  let handle;
  try {
    handle = await directory.getFileHandle(input.sha256);
    const saved = await handle.getFile();
    if (saved.size === input.byteLength) {
      const bytes = await saved.arrayBuffer();
      if (await verify(bytes, input)) return new Blob([bytes]);
    }
  } catch (error) {
    if (error.name !== 'NotFoundError') throw error;
  }
  // codeql[js/client-side-request-forgery] The caller explicitly grants this asset endpoint; downloads omit credentials, reject redirects and verify pinned size and digest.
  const response = await fetch(url, { credentials: 'omit', redirect: 'error', referrerPolicy: 'no-referrer' });
  if (!response.ok || !response.body) throw new Error('Pinned asset download failed');
  const reader = response.body.getReader();
  const chunks = [];
  let length = 0;
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      length += value.byteLength;
      if (length > input.byteLength) throw new RangeError('Pinned asset exceeds its declared size');
      chunks.push(value);
    }
  } finally {
    await reader.cancel();
    reader.releaseLock();
  }
  const downloaded = new Blob(chunks);
  const bytes = await downloaded.arrayBuffer();
  if (length !== input.byteLength || !(await verify(bytes, input))) {
    throw new Error('Pinned asset integrity mismatch');
  }
  handle ??= await directory.getFileHandle(input.sha256, { create: true });
  if (exclusive && handle.createSyncAccessHandle) {
    const access = await handle.createSyncAccessHandle();
    try {
      access.truncate(0);
      let written = 0;
      while (written < bytes.byteLength) {
        const count = access.write(new Uint8Array(bytes, written), { at: written });
        if (count <= 0) throw new Error('Pinned asset cache write made no progress');
        written += count;
      }
      access.flush();
    } finally {
      access.close();
    }
    return downloaded;
  }
  const writable = await handle.createWritable();
  try {
    await writable.write(downloaded);
    await writable.close();
  } catch (error) {
    await writable.abort().catch(() => {});
    throw error;
  }
  return downloaded;
}
