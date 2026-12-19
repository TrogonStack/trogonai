import { createHash } from 'node:crypto';
import { constants } from 'node:fs';
import { access, readFile, stat } from 'node:fs/promises';
import { join } from 'node:path';

export function isHostModule(path) {
  return /^\/src\/[a-z]+(?:-[a-z]+)*\.js$/.test(path);
}

export async function firstPartyColdConfig(env) {
  if (env.SANDBOX_FIRST_PARTY_COLD !== '1') return undefined;
  const exchange = env.SANDBOX_DARWIN_CHECKPOINT_TEST;
  if (!exchange) throw new Error('Cold acceptance requires SANDBOX_DARWIN_CHECKPOINT_TEST');
  try {
    await access(exchange, constants.X_OK);
    if (!(await stat(exchange)).isFile()) throw new Error('Expected an executable file');
  } catch (cause) {
    throw new Error('SANDBOX_DARWIN_CHECKPOINT_TEST must name an executable file', { cause });
  }
  const core = env.SANDBOX_ARM64_CORE;
  if (!core) throw new Error('Cold acceptance requires SANDBOX_ARM64_CORE');
  if (!env.SANDBOX_WASM_FIXTURES) throw new Error('Cold acceptance requires SANDBOX_WASM_FIXTURES');
  if (!(env.SANDBOX_CHROME || env.SANDBOX_FIREFOX)) throw new Error('Set SANDBOX_CHROME or SANDBOX_FIREFOX');
  return { core, exchange };
}

export async function browserCatalog(root, core) {
  const files = new Map();
  async function ref(name, path = join(root, name)) {
    const bytes = await readFile(path);
    const url = '/assets/' + name;
    files.set(url, path);
    return { url, sha256: createHash('sha256').update(bytes).digest('hex'), byteLength: bytes.length };
  }
  const m = JSON.parse(await readFile(join(root, 'disk.json')));
  const chunks = [];
  for (const i of m.presentChunks) {
    if (!Number.isSafeInteger(i) || i < 0) throw new Error('Invalid disk chunk index');
    chunks.push([i, await ref('chunks/' + i + '.bin')]);
  }
  const catalog = {
    module: core ? await ref('arm64-core.wasm', core) : await ref('runtime.wasm'),
    kernel: await ref('kernel'),
    initrd: await ref('initrd.cpio.gz'),
    disk: { size: m.totalBytes, chunkBytes: m.chunkSize, compression: m.compression, chunks },
  };
  if (!core) catalog.snapshot = await ref('snapshot.kwsn');
  return { catalog, files };
}
