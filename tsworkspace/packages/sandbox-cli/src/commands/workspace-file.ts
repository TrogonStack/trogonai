import {
  FileNotFoundError,
  FileOpFailedError,
  FileOpUnsupportedError,
  leaseId,
  type FileOp,
  type FileOpResponse,
} from '@trogonai/sandbox-ws-client';

import { connectClient, type GlobalOptions } from '../context.js';
import { printJson } from '../output.js';

type WorkspaceFileOp = Extract<FileOp, { op: 'list' | 'stat' | 'read' | 'write' | 'search' }>;

const MAX_REQUEST_BYTES = 768 * 1024;
const MAX_WRITE_BYTES = 512 * 1024;
const MAX_READ_BYTES = 256 * 1024;

async function readOperation(): Promise<WorkspaceFileOp> {
  const chunks: Buffer[] = [];
  let bytes = 0;
  for await (const chunk of process.stdin) {
    const buffer = Buffer.from(chunk);
    bytes += buffer.byteLength;
    if (bytes > MAX_REQUEST_BYTES) throw new Error('workspace file request is too large');
    chunks.push(buffer);
  }

  const input: unknown = JSON.parse(Buffer.concat(chunks).toString('utf8'));
  if (
    typeof input !== 'object' ||
    input === null ||
    !('op' in input) ||
    !('path' in input) ||
    typeof input.path !== 'string' ||
    input.path.length === 0 ||
    input.path.length > 4096 ||
    input.path.startsWith('/') ||
    input.path.includes('\0') ||
    input.path.split('/').includes('..')
  ) {
    throw new Error('expected a workspace file operation with a relative path');
  }
  switch (input.op) {
    case 'write':
      if (
        !('data' in input) ||
        typeof input.data !== 'string' ||
        Buffer.byteLength(input.data, 'base64') > MAX_WRITE_BYTES
      ) {
        throw new Error('invalid or oversized workspace file write');
      }
      break;
    case 'read': {
      const limit = 'max_bytes' in input ? input.max_bytes : MAX_READ_BYTES;
      if (typeof limit !== 'number' || !Number.isInteger(limit) || limit < 1 || limit > MAX_READ_BYTES) {
        throw new Error('invalid workspace file read limit');
      }
      return { ...(input as Extract<WorkspaceFileOp, { op: 'read' }>), max_bytes: limit };
    }
    case 'list':
    case 'stat':
    case 'search':
      break;
    default:
      throw new Error('unsupported workspace file operation');
  }
  return input as WorkspaceFileOp;
}

export async function runWorkspaceFileOperation(lease: string, global: GlobalOptions): Promise<void> {
  const operation = await readOperation();
  const { client } = await connectClient(global);
  try {
    let reply: FileOpResponse;
    try {
      reply = await client.fileOp(leaseId(lease), operation);
    } catch (error) {
      if (error instanceof FileNotFoundError) reply = { outcome: 'not_found', path: error.path };
      else if (error instanceof FileOpFailedError) {
        reply = { outcome: 'failed', kind: error.kind, message: error.message };
      } else if (error instanceof FileOpUnsupportedError) {
        reply = { outcome: 'unsupported', message: error.message };
      } else throw error;
    }
    printJson(reply);
  } finally {
    client.close();
  }
}
