import { readFile, rename, writeFile } from 'node:fs/promises';
import { join } from 'node:path';

const requestName = 'lifecycle-request-1.json';
const responseName = 'lifecycle-response-1.json';

export async function requestWorkerRestart(root, leaseId, { timeoutMs = 120_000, pollMs = 100 } = {}) {
  const request = {
    schema: 'native-worker-lifecycle-request-v1',
    sequence: 1,
    action: 'restart',
    lease_id: leaseId,
  };
  const temporary = join(root, `.${requestName}.${process.pid}.tmp`);
  await writeFile(temporary, JSON.stringify(request) + '\n', { flag: 'wx', mode: 0o600 });
  await rename(temporary, join(root, requestName));

  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      const response = JSON.parse(await readFile(join(root, responseName), 'utf8'));
      if (response.schema !== 'native-worker-lifecycle-response-v1' || response.sequence !== 1) {
        throw new Error('invalid worker lifecycle response');
      }
      return response;
    } catch (error) {
      if (error?.code !== 'ENOENT') throw error;
    }
    await new Promise((resolve) => setTimeout(resolve, pollMs));
  }
  throw new Error('worker restart response timed out');
}
