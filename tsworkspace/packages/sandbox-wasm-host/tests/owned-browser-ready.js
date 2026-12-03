import { link, mkdtemp, rmdir, unlink, writeFile } from 'node:fs/promises';

export async function publishReady(path, payload) {
  const directory = await mkdtemp(path + '.');
  const temporary = directory + '/ready';
  try {
    await writeFile(temporary, payload, { flag: 'wx', mode: 0o600 });
    await link(temporary, path);
  } finally {
    try {
      await unlink(temporary);
    } catch (error) {
      if (error.code !== 'ENOENT') throw error;
    }
    await rmdir(directory);
  }
}
