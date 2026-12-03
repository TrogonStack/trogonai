import { resolveAsset } from './asset.js';
import { sha256 } from './digest.js';

const compressionIds = new Map([
  ['raw', 0],
  ['lz4', 1],
  ['deflate', 2],
]);

function hexadecimal(bytes) {
  return Array.from(bytes, (byte) => byte.toString(16).padStart(2, '0')).join('');
}

export async function prepareDisk(disk) {
  const { size, chunkBytes, compression, chunks } = disk;
  if (!Number.isSafeInteger(size) || size <= 0 || size % 512 !== 0) {
    throw new RangeError('Disk size must be a positive whole number of sectors');
  }
  if (
    !Number.isInteger(chunkBytes) ||
    chunkBytes < 4096 ||
    chunkBytes > 4194304 ||
    (chunkBytes & (chunkBytes - 1)) !== 0
  ) {
    throw new RangeError('Invalid sparse disk chunk size');
  }
  const count = Math.ceil(size / chunkBytes);
  if (count > 16_777_216 || !compressionIds.has(compression) || !(chunks instanceof Map)) {
    throw new RangeError('Invalid sparse disk geometry or compression');
  }
  const bitmap = new Uint8Array(Math.ceil(count / 8));
  const packed = new Map();
  const identities = [];
  for (const index of Array.from(chunks.keys()).sort((a, b) => a - b)) {
    if (!Number.isInteger(index) || index < 0 || index >= count) {
      throw new RangeError('Chunk index is outside the disk');
    }
    const chunk = await resolveAsset(chunks.get(index));
    if (!(chunk instanceof Blob) || chunk.size === 0) {
      throw new TypeError('A present disk chunk must be a nonempty Blob');
    }
    if (chunk.size > 2 * chunkBytes) throw new RangeError('Packed chunk exceeds its size limit');
    const bytes = new Uint8Array(await chunk.arrayBuffer());
    packed.set(index, bytes);
    bitmap[index >>> 3] |= 1 << (index & 7);
    identities.push([index, hexadecimal(await sha256(bytes))]);
  }
  const manifest = JSON.stringify([1, size, chunkBytes, compression, identities]);
  const digest = await sha256(new TextEncoder().encode(manifest));
  return { size, chunkBytes, compressionId: compressionIds.get(compression), bitmap, packed, digest };
}
