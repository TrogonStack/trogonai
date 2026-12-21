import { constants } from 'node:fs';
import { open } from 'node:fs/promises';

/** Read a bounded regular file without blocking on a pipe or disclosing input on parse errors. */
export async function readJsonInput(path: string, label: string, limitKiB: number): Promise<unknown> {
  const limit = limitKiB * 1024;
  const sizeError = `${label} JSON file exceeds ${limitKiB} KiB`;
  const file = await open(path, constants.O_RDONLY | constants.O_NONBLOCK);
  const buffer = Buffer.alloc(limit + 1);
  let length = 0;
  try {
    const stat = await file.stat();
    if (!stat.isFile()) throw new Error(`${label} JSON input must be a regular file`);
    if (stat.size > limit) throw new Error(sizeError);
    while (length < buffer.length) {
      const { bytesRead } = await file.read(buffer, length, buffer.length - length, null);
      if (bytesRead === 0) break;
      length += bytesRead;
    }
  } finally {
    await file.close();
  }
  if (length > limit) throw new Error(sizeError);
  try {
    return JSON.parse(buffer.toString('utf8', 0, length));
  } catch {
    throw new Error(`invalid ${label} JSON file`);
  }
}
