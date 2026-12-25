import { create } from '@bufbuild/protobuf';
import { board } from '@trogonai/proto';

export const mediaTypes = ['image/png', 'image/jpeg', 'image/gif', 'image/webp', 'video/mp4', 'video/webm'] as const;

const maxFile = 256 * 1024;
const maxFiles = 8;
const maxTotal = 512 * 1024;

export function uploadProblem(files: readonly File[]): string | undefined {
  if (files.some((file) => file.size > maxFile)) return 'Each file must be 256 KiB or smaller.';
  if (files.length > maxFiles || files.reduce((size, file) => size + file.size, 0) > maxTotal) {
    return 'Choose up to eight files totaling 512 KiB or less.';
  }
  return undefined;
}

export async function toUploads(files: readonly File[]): Promise<board.IssueFormUpload[]> {
  return Promise.all(
    files.map(async (file) =>
      create(board.IssueFormUploadSchema, { name: file.name, content: new Uint8Array(await file.arrayBuffer()) }),
    ),
  );
}

export function dataUrl(contentType: string, content: Uint8Array): string {
  let binary = '';
  for (let offset = 0; offset < content.length; offset += 8192) {
    binary += String.fromCharCode(...content.subarray(offset, offset + 8192));
  }
  return `data:${contentType};base64,${btoa(binary)}`;
}
