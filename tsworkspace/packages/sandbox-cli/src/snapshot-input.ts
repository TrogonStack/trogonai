import { constants } from 'node:fs';
import { open } from 'node:fs/promises';

import {
  nativeSnapshotReferenceSchema,
  parseServerClientState,
  type SandboxNativeSnapshotReceipt,
} from '@trogonai/sandbox-ws-client';

// CLI receipts add metadata and indentation to the SDK's compact 64 KiB restart plan.
const SNAPSHOT_FILE_LIMIT_KIB = 512;
const SNAPSHOT_FILE_LIMIT_BYTES = SNAPSHOT_FILE_LIMIT_KIB * 1024;
const SNAPSHOT_FILE_SIZE_ERROR = `snapshot JSON file exceeds ${SNAPSHOT_FILE_LIMIT_KIB} KiB`;

export async function readNativeSnapshot(path: string): Promise<SandboxNativeSnapshotReceipt> {
  const file = await open(path, constants.O_RDONLY | constants.O_NONBLOCK);
  const buffer = Buffer.alloc(SNAPSHOT_FILE_LIMIT_BYTES + 1);
  let length = 0;
  try {
    const stat = await file.stat();
    if (!stat.isFile()) throw new Error('snapshot JSON input must be a regular file');
    if (stat.size > SNAPSHOT_FILE_LIMIT_BYTES) throw new Error(SNAPSHOT_FILE_SIZE_ERROR);
    while (length < buffer.length) {
      const { bytesRead } = await file.read(buffer, length, buffer.length - length, null);
      if (bytesRead === 0) break;
      length += bytesRead;
    }
  } finally {
    await file.close();
  }
  if (length > SNAPSHOT_FILE_LIMIT_BYTES) throw new Error(SNAPSHOT_FILE_SIZE_ERROR);
  const value: unknown = JSON.parse(buffer.toString('utf8', 0, length));
  if (value === null || typeof value !== 'object') throw new Error('expected a native snapshot reference or receipt');
  const reference = nativeSnapshotReferenceSchema.parse('reference' in value ? value.reference : value);
  const bytes = 'bytes' in value ? value.bytes : undefined;
  if (bytes !== undefined && (typeof bytes !== 'number' || !Number.isSafeInteger(bytes) || bytes < 0)) {
    throw new Error('invalid snapshot byte count');
  }
  const clientState = 'clientState' in value ? parseServerClientState(value.clientState) : undefined;
  return {
    reference,
    ...(bytes === undefined ? {} : { bytes }),
    ...(clientState === undefined ? {} : { clientState }),
  };
}
