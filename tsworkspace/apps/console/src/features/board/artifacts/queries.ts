import { useInfiniteQuery, useMutation, useQuery, useQueryClient, type QueryClient } from '@tanstack/react-query';
import { board } from '@trogonai/proto';

import { useBoardClient } from '../context';
import { boardKeys } from '../query-keys';

const slice = (boardId: string) => boardKeys.slice(boardId, 'artifacts');
const listKey = (boardId: string, issueId: string) => [...slice(boardId), 'list', issueId] as const;
const itemKey = (boardId: string, issueId: string, number: bigint) =>
  [...slice(boardId), 'item', issueId, String(number)] as const;
const versionsKey = (boardId: string, issueId: string, number: bigint) =>
  [...slice(boardId), 'versions', issueId, String(number)] as const;

export interface ArtifactScope {
  boardId: string;
  issueId: string;
}

export interface ArtifactRef extends ArtifactScope {
  number: bigint;
}

export function useIssueChoices(boardId: string) {
  const client = useBoardClient();
  return useQuery({
    queryKey: [...slice(boardId), 'issues'],
    queryFn: async ({ signal }) => (await client.listIssues({ boardId }, { signal })).issues,
  });
}

interface ListParam {
  afterNumber: bigint;
  ifOrder?: string;
}

export function useArtifactList({ boardId, issueId }: ArtifactScope) {
  const client = useBoardClient();
  return useInfiniteQuery({
    queryKey: listKey(boardId, issueId),
    initialPageParam: { afterNumber: 0n } as ListParam,
    queryFn: ({ pageParam, signal }) =>
      client.listIssueArtifacts(
        { boardId, issueId, order: 'manual', afterNumber: pageParam.afterNumber, ifOrder: pageParam.ifOrder },
        { signal },
      ),
    getNextPageParam: (last): ListParam | undefined =>
      last.nextAfterNumber === undefined ? undefined : { afterNumber: last.nextAfterNumber, ifOrder: last.orderToken },
  });
}

export function useArtifactItem({ boardId, issueId, number }: ArtifactRef, enabled: boolean) {
  const client = useBoardClient();
  return useQuery({
    queryKey: itemKey(boardId, issueId, number),
    enabled,
    queryFn: ({ signal }) => client.getIssueArtifact({ boardId, issueId, artifactNumber: number }, { signal }),
  });
}

export function useVersionList({ boardId, issueId, number }: ArtifactRef, enabled: boolean) {
  const client = useBoardClient();
  return useInfiniteQuery({
    queryKey: versionsKey(boardId, issueId, number),
    enabled,
    initialPageParam: 0n,
    queryFn: ({ pageParam, signal }) =>
      client.listArtifactVersions({ boardId, issueId, artifactNumber: number, afterRevision: pageParam }, { signal }),
    getNextPageParam: (last) => last.nextAfterRevision,
  });
}

export function useVersion({ boardId, issueId, number }: ArtifactRef, revision: bigint | undefined) {
  const client = useBoardClient();
  return useQuery({
    queryKey: [...versionsKey(boardId, issueId, number), 'record', String(revision)],
    enabled: revision !== undefined,
    queryFn: ({ signal }) =>
      client.getArtifactVersion({ boardId, issueId, artifactNumber: number, revision: revision! }, { signal }),
  });
}

export function useArtifactMedia(ref: ArtifactRef, revision: bigint, mediaId: string) {
  const client = useBoardClient();
  return useQuery({
    queryKey: [...slice(ref.boardId), 'media', ref.issueId, String(ref.number), String(revision), mediaId],
    staleTime: Infinity,
    queryFn: ({ signal }) =>
      client.getArtifactMedia(
        {
          boardId: ref.boardId,
          issueId: ref.issueId,
          artifactNumber: ref.number,
          revision,
          mediaId,
        },
        { signal },
      ),
  });
}

// Moves, edits and deletes change the order token, so the list restarts from its first page instead of
// refetching later pages with a token the server has already replaced.
async function refreshAfterChange(queryClient: QueryClient, { boardId, issueId }: ArtifactScope) {
  await Promise.all([
    queryClient.resetQueries({ queryKey: listKey(boardId, issueId) }),
    queryClient.invalidateQueries({ queryKey: [...slice(boardId), 'item', issueId] }),
    queryClient.invalidateQueries({ queryKey: [...slice(boardId), 'versions', issueId] }),
  ]);
}

export interface SaveArtifact {
  kind?: board.IssueArtifactKind;
  name: string;
  body?: string;
  attachments: board.IssueFormUpload[];
  idempotencyKey: string;
  artifact?: board.IssueArtifact;
}

export function useSaveArtifact(scope: ArtifactScope) {
  const client = useBoardClient();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: ({ artifact, kind, ...rest }: SaveArtifact) =>
      artifact
        ? client.updateIssueArtifact({
            ...scope,
            artifactNumber: artifact.number,
            ifRevision: artifact.revision,
            ...rest,
          })
        : client.createIssueArtifact({
            ...scope,
            kind: kind ?? board.IssueArtifactKind.GENERIC,
            name: rest.name,
            body: rest.body ?? '',
            attachments: rest.attachments,
            idempotencyKey: rest.idempotencyKey,
          }),
    onSuccess: () => refreshAfterChange(queryClient, scope),
  });
}

export function useDeleteArtifact(scope: ArtifactScope) {
  const client = useBoardClient();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: ({ artifact, idempotencyKey }: { artifact: board.IssueArtifact; idempotencyKey: string }) =>
      client.deleteIssueArtifact({
        ...scope,
        artifactNumber: artifact.number,
        ifRevision: artifact.revision,
        idempotencyKey,
      }),
    onSuccess: () => refreshAfterChange(queryClient, scope),
  });
}

export function useRestoreVersion(scope: ArtifactScope) {
  const client = useBoardClient();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (input: { artifact: board.IssueArtifact; revision: bigint; idempotencyKey: string }) =>
      client.restoreArtifactVersion({
        ...scope,
        artifactNumber: input.artifact.number,
        revision: input.revision,
        ifRevision: input.artifact.revision,
        idempotencyKey: input.idempotencyKey,
      }),
    onSuccess: () => refreshAfterChange(queryClient, scope),
  });
}

export function useMoveArtifact(scope: ArtifactScope) {
  const client = useBoardClient();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (input: { number: bigint; beforeNumber: bigint | undefined; orderToken: string }) =>
      client.moveIssueArtifact({
        ...scope,
        artifactNumber: input.number,
        beforeNumber: input.beforeNumber,
        ifOrder: input.orderToken,
      }),
    onSuccess: () => refreshAfterChange(queryClient, scope),
  });
}

export const artifactKindLabels = {
  [board.IssueArtifactKind.UNSPECIFIED]: 'Note',
  [board.IssueArtifactKind.GENERIC]: 'Note',
  [board.IssueArtifactKind.LINK]: 'Link',
  [board.IssueArtifactKind.PLAN]: 'Plan',
  [board.IssueArtifactKind.EMBEDDED_HTML]: 'HTML',
} as const;
