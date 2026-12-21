import {
  nativeSnapshotReferenceSchema,
  parseServerClientState,
  type SandboxNativeSnapshotReceipt,
} from '@trogonai/sandbox-ws-client';

import { readJsonInput } from './json-input.js';

export async function readNativeSnapshot(path: string): Promise<SandboxNativeSnapshotReceipt> {
  // CLI receipts add metadata and indentation to the SDK's compact 64 KiB restart plan.
  const value = await readJsonInput(path, 'snapshot', 512);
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
