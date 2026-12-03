import { readFile } from 'node:fs/promises';

export interface WorkspaceReservation {
  readonly id: string;
  readonly path: string;
  readonly commit: string;
  readonly branch: string;
}

const RESERVATION_ID = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
const COMMIT_ID = /^(?:[0-9a-f]{40}|[0-9a-f]{64})$/;

function isWorkspaceReservation(value: unknown): value is WorkspaceReservation {
  return (
    typeof value === 'object' &&
    value !== null &&
    'id' in value &&
    typeof value.id === 'string' &&
    RESERVATION_ID.test(value.id) &&
    'path' in value &&
    typeof value.path === 'string' &&
    value.path.startsWith('/') &&
    !value.path.includes('\0') &&
    value.path
      .slice(1)
      .split('/')
      .every((segment) => segment !== '' && segment !== '.' && segment !== '..') &&
    'commit' in value &&
    typeof value.commit === 'string' &&
    COMMIT_ID.test(value.commit) &&
    'branch' in value &&
    typeof value.branch === 'string' &&
    value.branch.length > 0 &&
    !value.branch.includes('\0')
  );
}

export async function readWorkspaceReservation(file: string): Promise<WorkspaceReservation> {
  let contents: string;
  try {
    contents = await readFile(file, 'utf8');
  } catch {
    throw new Error('could not read --workspace-reservation file');
  }

  let value: unknown;
  try {
    value = JSON.parse(contents);
  } catch {
    throw new Error('--workspace-reservation file is not valid JSON');
  }
  if (!isWorkspaceReservation(value)) {
    throw new Error('--workspace-reservation file must contain a workspace slot reservation');
  }
  return value;
}
