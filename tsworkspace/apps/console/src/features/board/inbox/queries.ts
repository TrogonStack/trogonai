import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import type { board } from '@trogonai/proto';

import { useBoardClient } from '../context';
import { boardKeys } from '../query-keys';

export const inboxKey = (boardId: string) => [...boardKeys.slice(boardId, 'inbox'), 'items'] as const;

export function useInboxQuery(boardId: string) {
  const client = useBoardClient();
  return useQuery({
    queryKey: inboxKey(boardId),
    queryFn: ({ signal }) => client.readInbox({ boardId }, { signal }),
    retry: false,
  });
}

export type InboxActionKind = 'mark-read' | 'dismiss' | 'snooze' | 'remind';

// An inbox action addresses an issue by its iss_ ID, or a task-only item by its thr_ thread ID.
export type InboxTarget = { case: 'issueId'; value: string } | { case: 'threadId'; value: string };

export function inboxTarget(item: board.InboxItem): InboxTarget {
  return item.issueId === undefined
    ? { case: 'threadId', value: item.threadId }
    : { case: 'issueId', value: item.issueId };
}

export interface InboxActionInput {
  kind: InboxActionKind;
  target: InboxTarget;
  revision: bigint;
}

const HOUR_MS = 3_600_000;

export function useInboxAction(boardId: string) {
  const client = useBoardClient();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: async ({ kind, target, revision }: InboxActionInput) => {
      const later = BigInt(Date.now() + HOUR_MS);
      switch (kind) {
        case 'mark-read':
          return client.markInboxRead({ boardId, target, throughRevision: revision });
        case 'dismiss':
          return client.dismissInboxItem({ boardId, target, throughRevision: revision });
        case 'snooze':
          return client.snoozeInboxItem({ boardId, target, untilMs: later });
        case 'remind':
          return client.setInboxReminder({ boardId, target, remindAtMs: later });
      }
    },
    onSuccess: () => queryClient.invalidateQueries({ queryKey: boardKeys.slice(boardId, 'inbox') }),
  });
}

// The unread count behind the Inbox badge. It shares the inbox query, so the badge and the inbox
// screen never disagree and one fetch feeds both.
export function useUnreadCount(boardId: string): number {
  const query = useInboxQuery(boardId);
  return query.isSuccess ? Number(query.data.unreadCount) : 0;
}
