import { sha256 } from './digest.js';

const magic = new TextEncoder().encode('TRGVM001');
const digestBytes = 32;
const headerBytes = magic.length + 3 * digestBytes;

function equalBytes(a, b) {
  return a.length === b.length && a.every((byte, index) => byte === b[index]);
}

export async function checkpointBlob(runtime, disk, state) {
  return new Blob([magic, runtime, disk, await sha256(state), state], {
    type: 'application/octet-stream',
  });
}

export async function readCheckpoint(blob, runtime, disk) {
  if (!(blob instanceof Blob) || blob.size <= headerBytes) throw new Error('Incomplete checkpoint');
  const header = new Uint8Array(await blob.slice(0, headerBytes).arrayBuffer());
  if (!equalBytes(header.subarray(0, magic.length), magic)) throw new Error('Unknown checkpoint format');
  let offset = magic.length;
  for (const expected of [runtime, disk]) {
    if (!equalBytes(header.subarray(offset, offset + digestBytes), expected)) {
      throw new Error('Checkpoint runtime or base disk differs');
    }
    offset += digestBytes;
  }
  const state = new Uint8Array(await blob.slice(headerBytes).arrayBuffer());
  if (!equalBytes(header.subarray(offset), await sha256(state))) throw new Error('Damaged checkpoint');
  return state;
}
