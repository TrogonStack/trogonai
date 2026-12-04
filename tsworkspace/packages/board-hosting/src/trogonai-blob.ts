import type { BlobStore } from '@vercel/board/backend-postgres';
import { z } from 'zod';

export type NextNatsBlobClient = {
  put(
    pathname: string,
    data: Uint8Array,
    options: {
      access: 'private';
      addRandomSuffix: false;
      allowOverwrite: false;
      contentType: string;
    },
  ): Promise<unknown>;
  get(
    pathname: string,
    options: { access: 'private' },
  ): Promise<
    { statusCode: 200; stream: ReadableStream<Uint8Array>; blob: { contentType: string } } | { statusCode: 304 } | null
  >;
};

const relativeObjectKey = z
  .string()
  .regex(/^[a-zA-Z0-9._-]+(?:\/[a-zA-Z0-9._-]+)*$/, 'Expected a relative object key')
  .refine((key) => key.split('/').every((part) => part !== '.' && part !== '..'), 'Expected a relative object key');

export function trogonAiBlob(blob: NextNatsBlobClient): BlobStore {
  return {
    async put(key, data, contentType) {
      await blob.put(relativeObjectKey.parse(key), data, {
        access: 'private',
        addRandomSuffix: false,
        allowOverwrite: false,
        contentType,
      });
    },
    async get(key) {
      const found = await blob.get(relativeObjectKey.parse(key), { access: 'private' });
      if (found?.statusCode !== 200) return null;
      return { data: found.stream, contentType: found.blob.contentType };
    },
  };
}
