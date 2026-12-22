import { clone, create, equals } from '@bufbuild/protobuf';
import { useInfiniteQuery, useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { board } from '@trogonai/proto';
import { useEffect, useRef } from 'react';

import { useBoardClient } from '../context';
import { boardKeys, invalidateBoardIssues } from '../query-keys';
import { boardRestPath, useBoardRest } from '../rest';
import type { ScheduleSpec } from './delivery';
import { readExternalDelivery, type ExternalDelivery } from './external';
import { activityKinds, workspaceKinds, type TaskStateFilter } from './model';
import type { TaskAction } from './tab-state';

export interface ThreadFilters {
  channel: string;
  text: string;
  labels: string[];
}

export interface TaskFilters {
  state: TaskStateFilter;
  channel: string;
  owner: string;
  assignee: string;
  labels: string[];
}

const activityLimit = 100;
const taskPageSize = 50;
const scheduleLimit = 500;
const key = (boardId: string, ...parts: unknown[]) => [...boardKeys.slice(boardId, 'channels'), ...parts];

export function useChannelsBoardQuery(boardId: string) {
  const client = useBoardClient();
  return useQuery({
    queryKey: key(boardId, 'board'),
    queryFn: ({ signal }) => client.getBoard({ boardId, includeActivity: true }, { signal }),
  });
}

export function useThreadsQuery(boardId: string, filters: ThreadFilters, enabled: boolean) {
  const client = useBoardClient();
  return useQuery({
    queryKey: key(boardId, 'threads', filters),
    enabled,
    queryFn: ({ signal }) =>
      client.listThreads(
        { boardId, channel: filters.channel, text: filters.text || undefined, label: filters.labels },
        { signal },
      ),
  });
}

export function useActivityQuery(boardId: string, filters: ThreadFilters, enabled: boolean) {
  const client = useBoardClient();
  return useQuery({
    queryKey: key(boardId, 'activity', filters),
    enabled,
    queryFn: ({ signal }) =>
      client.readEvents(
        {
          boardId,
          recent: true,
          limit: activityLimit,
          filter: { kinds: activityKinds, channel: filters.channel || undefined },
          messageFilter: { text: filters.text || undefined, label: filters.labels },
        },
        { signal },
      ),
  });
}

export function useThreadQuery(boardId: string, threadId: string | undefined) {
  const client = useBoardClient();
  return useQuery({
    queryKey: key(boardId, 'thread', threadId),
    enabled: Boolean(threadId),
    queryFn: ({ signal }) => client.getThread({ boardId, threadId: threadId!, includeTaskAccess: true }, { signal }),
  });
}

// Slack delivery records for one thread. A failed read or a reply for another thread is unavailable,
// never an error, so the thread itself still renders.
export function useExternalDeliveryQuery(boardId: string, threadId: string | undefined) {
  const rest = useBoardRest();
  return useQuery<ExternalDelivery>({
    queryKey: key(boardId, 'external', threadId),
    enabled: Boolean(threadId),
    queryFn: async ({ signal }) => {
      try {
        const response = await rest(boardRestPath(boardId, 'threads', threadId!, 'external'), { signal });
        return readExternalDelivery(threadId!, await response.json());
      } catch (error) {
        if (signal.aborted) throw error;
        return { kind: 'unavailable' };
      }
    },
  });
}

export function useTasksQuery(boardId: string, filters: TaskFilters, enabled: boolean) {
  const client = useBoardClient();
  return useInfiniteQuery({
    queryKey: key(boardId, 'tasks', filters),
    enabled,
    initialPageParam: '',
    queryFn: ({ signal, pageParam }) =>
      client.listTasks(
        {
          boardId,
          state: filters.state,
          channel: filters.channel,
          owner: filters.owner || undefined,
          assignee: filters.assignee || undefined,
          label: filters.labels,
          after: pageParam || undefined,
          limit: taskPageSize,
        },
        { signal },
      ),
    getNextPageParam: (page) => page.next || undefined,
  });
}

export function useSchedulesQuery(boardId: string) {
  const client = useBoardClient();
  return useQuery({
    queryKey: key(boardId, 'schedules'),
    queryFn: ({ signal }) => client.listSchedules({ boardId, limit: scheduleLimit }, { signal }),
  });
}

// A write that failed or was never answered keeps its key, so retrying the same content is the same write.
export function useIdempotencyKey() {
  const current = useRef<{ fingerprint: string; key: string } | undefined>(undefined);
  return {
    take: (fingerprint: string) => {
      if (current.current?.fingerprint !== fingerprint) {
        current.current = { fingerprint, key: crypto.randomUUID() };
      }
      return current.current.key;
    },
    release: () => {
      current.current = undefined;
    },
  };
}

function useChannelsInvalidation(boardId: string) {
  const queryClient = useQueryClient();
  return () => queryClient.invalidateQueries({ queryKey: boardKeys.slice(boardId, 'channels') });
}

export function useWriteMessage(boardId: string) {
  const client = useBoardClient();
  const queryClient = useQueryClient();
  const invalidateChannels = useChannelsInvalidation(boardId);
  // A reply can land in an issue's discussion thread, so the issues slice refreshes too.
  const invalidate = () => Promise.all([invalidateChannels(), invalidateBoardIssues(queryClient, boardId)]);
  return useMutation({
    mutationFn: (request: Parameters<typeof client.writeMessage>[0]) => client.writeMessage(request),
    onSuccess: invalidate,
  });
}

export function useChangeReaction(boardId: string) {
  const client = useBoardClient();
  const invalidate = useChannelsInvalidation(boardId);
  return useMutation({
    mutationFn: (request: Parameters<typeof client.changeMessageReaction>[0]) => client.changeMessageReaction(request),
    onSuccess: invalidate,
  });
}

export function useChangeTask(boardId: string) {
  const client = useBoardClient();
  const invalidate = useChannelsInvalidation(boardId);
  return useMutation({
    mutationFn: (request: Parameters<typeof client.changeTask>[0]) => client.changeTask(request),
    onSettled: invalidate,
  });
}

// Task writes for the task panel. The panel owns its write keys and refreshes, as the old page did:
// a write is followed by a read of the thread whose success or failure the panel reports.
export function useTaskWrites(boardId: string, threadId: string, taskId: string) {
  const client = useBoardClient();
  const queryClient = useQueryClient();
  return {
    change: (request: { idempotencyKey: string; action: TaskAction }) =>
      client.changeTask({ boardId, taskId, ...request }),
    refresh: async () => {
      await queryClient.refetchQueries(
        { queryKey: key(boardId, 'thread', threadId), exact: true },
        { throwOnError: true },
      );
      void queryClient.invalidateQueries({
        queryKey: boardKeys.slice(boardId, 'channels'),
        predicate: (query) => query.queryKey[3] !== 'thread',
      });
    },
  };
}

function matchesSchedule(stored: board.ScheduleSpec, requested: ScheduleSpec) {
  // Board expands the submitted upload IDs into attachment descriptors on reads.
  const spec = clone(board.ScheduleSpecSchema, stored);
  if (spec.content?.attachments.length) {
    spec.content.attachmentIds = spec.content.attachments.map((file) => file.id);
    spec.content.attachments = [];
  }
  return equals(board.ScheduleSpecSchema, spec, create(board.ScheduleSpecSchema, requested));
}

export function useCreateSchedule(boardId: string) {
  const client = useBoardClient();
  const invalidate = useChannelsInvalidation(boardId);
  return useMutation({
    mutationFn: async (request: { boardId: string; scheduleId: string; spec: ScheduleSpec }) => {
      const { boardId, scheduleId, spec } = request;
      // Creating with a missing ID would register new work after the deadline. Only recover an existing match.
      const elapsed = spec.firstAtMs <= BigInt(Date.now());
      const schedule = elapsed
        ? await client.getSchedule({ boardId, scheduleId })
        : await client.createSchedule(request);
      if (elapsed && (schedule.id !== scheduleId || !schedule.spec || !matchesSchedule(schedule.spec, spec))) {
        throw new Error('Could not confirm the original schedule. Check Scheduled messages before trying again.');
      }
      if (schedule.state === board.Schedule_State.CANCELED)
        throw new Error('Schedule was canceled. Choose a new send time.');
      if (schedule.state === board.Schedule_State.ACCESS_REVOKED) throw new Error('Schedule access was revoked.');
      return schedule;
    },
    onSuccess: invalidate,
  });
}

export function useCancelSchedule(boardId: string) {
  const client = useBoardClient();
  const invalidate = useChannelsInvalidation(boardId);
  return useMutation({
    mutationFn: (scheduleId: string) => client.cancelSchedule({ boardId, scheduleId }),
    onSuccess: invalidate,
  });
}

const maxDeadline = 2_147_483_647;

// One Tail subscription refreshes every channels query and hands events to `onEvents`.
// A dropped stream reconnects after a second and refreshes once, to catch up on missed changes.
export function useBoardTail(
  boardId: string,
  options: { enabled: boolean; onEvents?: (events: board.Event[]) => void; retryMs?: number },
) {
  const client = useBoardClient();
  const queryClient = useQueryClient();
  const onEvents = useRef(options.onEvents);
  onEvents.current = options.onEvents;
  const retryMs = options.retryMs ?? 1000;
  useEffect(() => {
    if (!options.enabled) return;
    const controller = new AbortController();
    const refresh = () => queryClient.invalidateQueries({ queryKey: boardKeys.slice(boardId, 'channels') });
    void (async () => {
      while (!controller.signal.aborted) {
        try {
          const stream = client.tail(
            { boardId, filter: { kinds: workspaceKinds, includeBookkeeping: true } },
            { signal: controller.signal, timeoutMs: maxDeadline },
          );
          let opened = false;
          for await (const event of stream) {
            if (!opened) {
              opened = true;
              void refresh();
            }
            onEvents.current?.([event]);
            void refresh();
          }
        } catch {
          // Reopening the tail also refreshes changes missed while disconnected.
        }
        if (controller.signal.aborted) return;
        await new Promise((resolve) => setTimeout(resolve, retryMs));
        if (!controller.signal.aborted) void refresh();
      }
    })();
    return () => controller.abort();
  }, [boardId, client, queryClient, options.enabled, retryMs]);
}
