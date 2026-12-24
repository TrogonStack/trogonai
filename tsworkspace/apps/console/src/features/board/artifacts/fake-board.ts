import { create } from '@bufbuild/protobuf';
import { Code, ConnectError } from '@connectrpc/connect';
import { board } from '@trogonai/proto';
import { vi } from 'vitest';

import type { BoardClient } from '../client';

interface Stored {
  versions: board.IssueArtifact[];
  media: Map<string, Uint8Array>;
}

// An in-memory Board for one issue's artifacts: manual order with an order token, version history,
// idempotent writes and uploaded media, enough to drive the screens through real round trips.
export function fakeArtifactBoard(options: { pageSize?: number; issues?: board.Issue[] } = {}) {
  const stored = new Map<bigint, Stored>();
  let order: bigint[] = [];
  let orderVersion = 1;
  let next = 1n;
  const seen = new Map<string, board.IssueArtifact>();
  const token = () => `order-${orderVersion}`;
  const current = (number: bigint) => {
    const entry = stored.get(number);
    if (!entry) throw new ConnectError('artifact not found', Code.NotFound);
    return entry.versions.at(-1)!;
  };
  const withKey = <T>(key: string | undefined, produce: () => T): T => {
    if (key && seen.has(key)) return seen.get(key) as T;
    const value = produce();
    if (key) seen.set(key, value as board.IssueArtifact);
    return value;
  };
  const publish = (
    number: bigint,
    patch: Partial<Pick<board.IssueArtifact, 'name' | 'body' | 'attachments'>>,
    media: Map<string, Uint8Array> = new Map(),
  ) => {
    const entry = stored.get(number)!;
    const previous = entry.versions.at(-1)!;
    const revision = previous.revision + 1n;
    const version = create(board.IssueArtifactSchema, {
      ...previous,
      ...patch,
      revision,
      updatedBy: 'ada',
      updatedAtMs: BigInt(Date.UTC(2026, 0, 2)),
    });
    for (const [id, content] of media) entry.media.set(id, content);
    entry.versions.push(version);
    return version;
  };
  const fail = (message: string): never => {
    throw new ConnectError(message, Code.FailedPrecondition);
  };
  const calls = {
    create: vi.fn(),
    update: vi.fn(),
    delete: vi.fn(),
    restore: vi.fn(),
    move: vi.fn(),
    list: vi.fn(),
  };
  const attachmentsOf = (number: bigint, uploads: board.IssueFormUpload[]) => {
    const media = new Map<string, Uint8Array>();
    const attachments = uploads.map((upload, index) => {
      const id = `m${number}-${stored.get(number)?.media.size ?? 0}-${index}`;
      media.set(id, upload.content);
      const contentType = upload.name.endsWith('.webm') ? 'video/webm' : 'image/png';
      return create(board.ArtifactMediaSchema, {
        id,
        name: upload.name,
        contentType,
        size: upload.content.length,
      });
    });
    return { attachments, media };
  };
  const client = {
    listIssues: vi.fn(async () => create(board.IssuePageSchema, { issues: options.issues ?? [] })),
    listIssueArtifacts: vi.fn(async (request: board.ListIssueArtifactsRequest) => {
      calls.list(request);
      if (request.ifOrder !== undefined && request.ifOrder !== token()) fail('the artifact order changed');
      const start = request.afterNumber === 0n ? 0 : order.indexOf(request.afterNumber) + 1;
      const size = options.pageSize ?? 50;
      const page = order.slice(start, start + size);
      const more = start + size < order.length;
      return create(board.IssueArtifactPageSchema, {
        artifacts: page.map(current),
        nextAfterNumber: more ? page.at(-1) : undefined,
        orderToken: token(),
      });
    }),
    getIssueArtifact: vi.fn(async (request: board.GetIssueArtifactRequest) => current(request.artifactNumber)),
    createIssueArtifact: vi.fn(async (request: board.CreateIssueArtifactRequest) => {
      calls.create(request);
      return withKey(request.idempotencyKey, () => {
        const number = next++;
        const { attachments, media } = attachmentsOf(number, request.attachments);
        const version = create(board.IssueArtifactSchema, {
          id: `art-${number}`,
          number,
          issueId: request.issueId,
          kind: request.kind,
          name: request.name,
          body: request.body,
          revision: 1n,
          creator: 'ada',
          updatedBy: 'ada',
          attachments,
        });
        stored.set(number, { versions: [version], media });
        order = [...order, number];
        orderVersion += 1;
        return version;
      });
    }),
    updateIssueArtifact: vi.fn(async (request: board.UpdateIssueArtifactRequest) => {
      calls.update(request);
      return withKey(request.idempotencyKey, () => {
        const existing = current(request.artifactNumber);
        if (request.ifRevision !== undefined && request.ifRevision !== existing.revision) fail('stale revision');
        const { attachments, media } = attachmentsOf(request.artifactNumber, request.attachments);
        return publish(
          request.artifactNumber,
          {
            name: request.name ?? existing.name,
            body: request.body ?? existing.body,
            attachments: request.attachments.length ? attachments : existing.attachments,
          },
          media,
        );
      });
    }),
    deleteIssueArtifact: vi.fn(async (request: board.DeleteIssueArtifactRequest) => {
      calls.delete(request);
      const existing = current(request.artifactNumber);
      if (request.ifRevision !== undefined && request.ifRevision !== existing.revision) fail('stale revision');
      stored.delete(request.artifactNumber);
      order = order.filter((number) => number !== request.artifactNumber);
      orderVersion += 1;
      return create(board.DeletedIssueArtifactSchema, { number: request.artifactNumber, revision: existing.revision });
    }),
    listArtifactVersions: vi.fn(async (request: board.ListArtifactVersionsRequest) => {
      const versions = stored.get(request.artifactNumber)!.versions.filter((v) => v.revision > request.afterRevision);
      const size = options.pageSize ?? 50;
      const page = versions.slice(0, size);
      return create(board.ArtifactVersionPageSchema, {
        versions: page.map((v) =>
          create(board.ArtifactVersionSummarySchema, { revision: v.revision, name: v.name, author: v.updatedBy }),
        ),
        nextAfterRevision: versions.length > size ? page.at(-1)!.revision : undefined,
      });
    }),
    getArtifactVersion: vi.fn(async (request: board.GetArtifactVersionRequest) => {
      const version = stored.get(request.artifactNumber)?.versions.find((v) => v.revision === request.revision);
      if (!version) throw new ConnectError('version not found', Code.NotFound);
      return version;
    }),
    restoreArtifactVersion: vi.fn(async (request: board.RestoreArtifactVersionRequest) => {
      calls.restore(request);
      return withKey(request.idempotencyKey, () => {
        const existing = current(request.artifactNumber);
        if (request.ifRevision !== existing.revision) fail('stale revision');
        const old = stored.get(request.artifactNumber)!.versions.find((v) => v.revision === request.revision)!;
        return publish(request.artifactNumber, { name: old.name, body: old.body, attachments: old.attachments });
      });
    }),
    moveIssueArtifact: vi.fn(async (request: board.MoveIssueArtifactRequest) => {
      calls.move(request);
      if (request.ifOrder !== token()) fail('the artifact order changed');
      const rest = order.filter((number) => number !== request.artifactNumber);
      const at = request.beforeNumber === undefined ? rest.length : rest.indexOf(request.beforeNumber);
      order = [...rest.slice(0, at), request.artifactNumber, ...rest.slice(at)];
      orderVersion += 1;
      return create(board.MovedIssueArtifactSchema, { artifactNumber: request.artifactNumber, orderToken: token() });
    }),
    getArtifactMedia: vi.fn(async (request: board.GetArtifactMediaRequest) => {
      const content = stored.get(request.artifactNumber)?.media.get(request.mediaId);
      if (!content) throw new ConnectError('media not found', Code.NotFound);
      return create(board.IssueFormUploadSchema, { name: request.mediaId, content });
    }),
  };
  return {
    client: client as unknown as BoardClient,
    rpc: client,
    calls,
    names: () => order.map((number) => current(number).name),
    seed: (artifact: { kind: board.IssueArtifactKind; name: string; body: string }) => {
      const number = next++;
      stored.set(number, {
        versions: [
          create(board.IssueArtifactSchema, {
            id: `art-${number}`,
            number,
            revision: 1n,
            ...artifact,
            updatedBy: 'ada',
          }),
        ],
        media: new Map(),
      });
      order = [...order, number];
      orderVersion += 1;
      return number;
    },
  };
}
