import { useQuery, useQueryClient, type QueryKey, type UseQueryResult } from '@tanstack/react-query';
import { board } from '@trogonai/proto';
import { useEffect, useMemo, useRef } from 'react';

import { taskKinds } from '../channels/model';
import { usePageHidden } from '../channels/page-lifecycle';
import { useBoardClient } from '../context';
import { boardKeys } from '../query-keys';
import { useTail } from '../tail';
import { useLocalMidnight } from './clock';
import { agentsViewOf, reviewOf, type AgentsView, type Group, type ReviewCard } from './model';

const listLimit = 50;
// Presence never reaches the event stream, and this also picks up whatever a dropped stream missed.
const pollMs = 15_000;
// An agents read scans every thread of the board, so events within this window share one.
export const coalesceMs = 3000;

const keys = {
  all: (boardId: string) => boardKeys.slice(boardId, 'agents'),
  agents: (boardId: string) => [...keys.all(boardId), 'agents'],
  review: (boardId: string) => [...keys.all(boardId), 'review'],
};

// A lease renewal changes nothing on the page, and a working agent renews for as long as it works.
const agentKinds = new Set(taskKinds.filter((kind) => kind !== 'task.renewed'));
// Board matches this kind against every status change, but delivers the event under its own `issue.*` kind.
const tailKinds = [...agentKinds, 'issue.status_changed'];

export interface Source<T> {
  readonly data: T | undefined;
  readonly error: unknown;
  // By the viewer's clock.
  readonly updatedAtMs: number;
}

// Query forgets the error of a source that never loaded each time it polls again, which would flash between
// the error and the loading state. This keeps the error until a read succeeds.
function useSource<T>(query: UseQueryResult<T>): Source<T> {
  const failure = useRef<unknown>(undefined);
  if (query.isSuccess) failure.current = undefined;
  else if (query.error) failure.current = query.error;
  return {
    data: query.data,
    error: failure.current,
    updatedAtMs: query.dataUpdatedAt,
  };
}

export function useAgentsQuery(boardId: string): Source<AgentsView> {
  const client = useBoardClient();
  const doneSinceMs = useLocalMidnight();
  return useSource(
    useQuery({
      queryKey: [...keys.agents(boardId), doneSinceMs],
      queryFn: async ({ signal }) =>
        agentsViewOf(
          await client.getBoardAgents({ boardId, doneSinceMs: BigInt(doneSinceMs), limit: listLimit }, { signal }),
        ),
      refetchInterval: pollMs,
      retry: false,
    }),
  );
}

// The board view is the one issue read that filters by status and also reports the total behind a cut list.
export function useReviewQuery(boardId: string): Source<Group<ReviewCard>> {
  const client = useBoardClient();
  return useSource(
    useQuery({
      queryKey: keys.review(boardId),
      queryFn: async ({ signal }) => {
        const response = await client.getRepositoryBoard(
          { boardId, filter: { statuses: [board.IssueStatus.IN_REVIEW] }, pageSize: listLimit },
          { signal },
        );
        return reviewOf(response.columns.find((column) => column.status === board.IssueStatus.IN_REVIEW));
      },
      refetchInterval: pollMs,
      retry: false,
    }),
  );
}

// Runs `refetch` once for all the requests in a window, and never while an earlier run is still going.
// `refetch` answers false when it could not start a read of its own, and is then tried again.
function coalesce(refetch: () => Promise<boolean>) {
  let timer: ReturnType<typeof setTimeout> | undefined;
  let running = false;
  let again = false;
  const schedule = () => {
    timer ??= setTimeout(run, coalesceMs);
  };
  async function run() {
    timer = undefined;
    running = true;
    again = false;
    const started = await refetch();
    running = false;
    if (again || !started) schedule();
  }
  return {
    request: () => {
      if (running) again = true;
      else schedule();
    },
    cancel: () => {
      clearTimeout(timer);
      timer = undefined;
      again = false;
    },
  };
}

export function useAgentsUpdates(boardId: string) {
  const queryClient = useQueryClient();
  const refresh = useMemo(() => {
    const refetch = (queryKey: QueryKey) => async () => {
      // Query reads again when a hidden tab is shown.
      if (document.visibilityState === 'hidden') return true;
      const active = { queryKey, type: 'active' } as const;
      // A read already in flight may have started before the event, so it does not count as this one.
      const joined = queryClient.isFetching(active) > 0;
      await queryClient.refetchQueries(active, { cancelRefetch: false });
      return !joined;
    };
    return { agents: coalesce(refetch(keys.agents(boardId))), review: coalesce(refetch(keys.review(boardId))) };
  }, [boardId, queryClient]);
  useEffect(
    () => () => {
      refresh.agents.cancel();
      refresh.review.cancel();
    },
    [refresh],
  );
  // A page in the back/forward cache keeps no live stream open.
  const hidden = usePageHidden();
  useTail(boardId, {
    enabled: !hidden,
    kinds: tailKinds,
    onEvent: ({ kind }) => {
      if (agentKinds.has(kind)) refresh.agents.request();
      else if (kind.startsWith('issue.')) refresh.review.request();
    },
  });
  return () => queryClient.refetchQueries({ queryKey: keys.all(boardId), type: 'active' }, { cancelRefetch: false });
}
