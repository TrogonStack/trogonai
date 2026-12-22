import { create, toJsonString } from '@bufbuild/protobuf';
import { useQuery, useInfiniteQuery } from '@tanstack/react-query';
import { board } from '@trogonai/proto';

import { useBoardClient } from '../context';
import { boardKeys } from '../query-keys';
import { PAGE_SIZE } from './model';

const sliceKey = (boardId: string, ...rest: readonly unknown[]) => [...boardKeys.slice(boardId, 'issues'), ...rest];

// A saved view's filter changes the result, so it is part of the cache key in its canonical JSON form.
const filterKey = (filter?: board.IssueFilter) => (filter ? toJsonString(board.IssueFilterSchema, filter) : null);

export const issueKeys = {
  all: (boardId: string) => sliceKey(boardId),
  list: (boardId: string) => sliceKey(boardId, 'list'),
  board: (boardId: string, query: string, filter?: board.IssueFilter) =>
    sliceKey(boardId, 'board', query, filterKey(filter)),
  search: (boardId: string, query: string, filter?: board.IssueFilter) =>
    sliceKey(boardId, 'search', query, filterKey(filter)),
  workflow: (boardId: string) => sliceKey(boardId, 'workflow'),
  views: (boardId: string) => sliceKey(boardId, 'views'),
  definitions: (boardId: string, channel: string) => sliceKey(boardId, 'definitions', channel),
  metadata: (boardId: string) => sliceKey(boardId, 'metadata'),
  detail: (boardId: string, issueId: string) => sliceKey(boardId, 'detail', issueId),
  location: (boardId: string, issueId: string) => sliceKey(boardId, 'location', issueId),
  relationships: (boardId: string, issueId: string) => sliceKey(boardId, 'relationships', issueId),
  thread: (boardId: string, threadId: string) => sliceKey(boardId, 'thread', threadId),
  access: (boardId: string, channel: string) => sliceKey(boardId, 'access', channel),
  suggestions: (boardId: string, issueId: string) => sliceKey(boardId, 'suggestions', issueId),
  forms: (boardId: string) => sliceKey(boardId, 'forms'),
  channels: (boardId: string) => sliceKey(boardId, 'channels'),
  dashboard: () => boardKeys.dashboard(),
};

export function useIssuesQuery(boardId: string) {
  const client = useBoardClient();
  return useQuery({
    queryKey: issueKeys.list(boardId),
    queryFn: async ({ signal }) => (await client.listIssues({ boardId }, { signal })).issues,
  });
}

export interface RepositoryBoardPages {
  readonly pages: readonly board.RepositoryBoard[];
}

export function useRepositoryBoardQuery(boardId: string, query: string, filter?: board.IssueFilter) {
  const client = useBoardClient();
  return useInfiniteQuery({
    queryKey: issueKeys.board(boardId, query, filter),
    initialPageParam: undefined as string | undefined,
    queryFn: ({ signal, pageParam }) =>
      client.getRepositoryBoard(
        { boardId, query, filter, pageSize: PAGE_SIZE, ...(pageParam ? { pageToken: pageParam } : {}) },
        { signal },
      ),
    getNextPageParam: (last) => last.nextPageToken,
  });
}

export function useSearchIssuesQuery(boardId: string, query: string, enabled: boolean, filter?: board.IssueFilter) {
  const client = useBoardClient();
  return useInfiniteQuery({
    queryKey: issueKeys.search(boardId, query, filter),
    enabled,
    initialPageParam: undefined as string | undefined,
    queryFn: ({ signal, pageParam }) =>
      client.searchIssues(
        { boardId, query, filter, pageSize: PAGE_SIZE, ...(pageParam ? { pageToken: pageParam } : {}) },
        { signal },
      ),
    getNextPageParam: (last) => last.nextPageToken,
  });
}

export function useWorkflowQuery(boardId: string) {
  const client = useBoardClient();
  return useQuery({
    queryKey: issueKeys.workflow(boardId),
    queryFn: ({ signal }) => client.getBoardWorkflow({ boardId }, { signal }),
  });
}

export function useViewsQuery(boardId: string) {
  const client = useBoardClient();
  return useQuery({
    queryKey: issueKeys.views(boardId),
    queryFn: async ({ signal }) => (await client.listIssueViews({ boardId }, { signal })).views,
  });
}

export function useDefinitionsQuery(boardId: string, channel: string) {
  const client = useBoardClient();
  return useQuery({
    queryKey: issueKeys.definitions(boardId, channel),
    queryFn: async ({ signal }) =>
      (await client.listTenantIssueDefinitions({ boardId, channel, includeRetired: true }, { signal })).entries,
  });
}

export function useMetadataQuery(boardId: string) {
  const client = useBoardClient();
  return useQuery({
    queryKey: issueKeys.metadata(boardId),
    queryFn: async ({ signal }) => (await client.listIssueMetadata({ boardId }, { signal })).entries,
  });
}

export function useIssueQuery(boardId: string, issueId: string) {
  const client = useBoardClient();
  return useQuery({
    queryKey: issueKeys.detail(boardId, issueId),
    queryFn: ({ signal }) => client.getIssue({ boardId, issueId }, { signal }),
  });
}

export function useRelationshipsQuery(boardId: string, issueId: string) {
  const client = useBoardClient();
  return useQuery({
    queryKey: issueKeys.relationships(boardId, issueId),
    queryFn: ({ signal }) => client.getIssueRelationships({ boardId, issueId }, { signal }),
  });
}

function useThreadQuery<T>(boardId: string, threadId: string, select: (thread: board.Thread) => T) {
  const client = useBoardClient();
  return useQuery({
    queryKey: issueKeys.thread(boardId, threadId),
    queryFn: ({ signal }) => client.getThread({ boardId, threadId }, { signal }),
    select,
    enabled: threadId !== '',
  });
}

const commentsOf = (thread: board.Thread) => thread.messages.slice(1);
const taskOf = (thread: board.Thread) => thread.task ?? null;

/** The discussion is the issue's thread (`Issue.threadId`, not the issue ID); its first message is the issue body,
 * the rest are comments. */
export function useCommentsQuery(boardId: string, threadId: string) {
  return useThreadQuery(boardId, threadId, commentsOf);
}

/** The worker task linked to the issue's thread, or null when the issue is not queued. */
export function useWorkerTaskQuery(boardId: string, threadId: string) {
  return useThreadQuery(boardId, threadId, taskOf);
}

export function useCanManageQuery(boardId: string, channel: string) {
  const client = useBoardClient();
  return useQuery({
    queryKey: issueKeys.access(boardId, channel),
    queryFn: async ({ signal }) => {
      const decision = await client.explainAccess({ boardId, channel }, { signal });
      return decision.permissions.includes(board.Permission.MANAGE);
    },
  });
}

export function useSuggestionsQuery(boardId: string, issueId: string) {
  const client = useBoardClient();
  return useQuery({
    queryKey: issueKeys.suggestions(boardId, issueId),
    queryFn: async ({ signal }) =>
      (await client.listIssueSuggestions({ boardId, issueId, state: 'all' }, { signal })).suggestions,
  });
}

export function useFormsQuery(boardId: string, enabled: boolean) {
  const client = useBoardClient();
  return useQuery({
    queryKey: issueKeys.forms(boardId),
    enabled,
    queryFn: async ({ signal }) => (await client.listIssueForms({ boardId }, { signal })).forms,
  });
}

export function emptyFilter(): board.IssueFilter {
  return create(board.IssueFilterSchema, {});
}

/** The board's channels, for the issue composer's default and suggestions. */
export function useBoardChannelsQuery(boardId: string) {
  const client = useBoardClient();
  return useQuery({
    queryKey: issueKeys.channels(boardId),
    queryFn: async ({ signal }) => [...(await client.getBoard({ boardId }, { signal })).channels],
  });
}
