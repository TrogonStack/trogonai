import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';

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

export interface InboxActionInput {
  kind: InboxActionKind;
  issueId: string;
  revision: bigint;
}

const HOUR_MS = 3_600_000;

export function useInboxAction(boardId: string) {
  const client = useBoardClient();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: async ({ kind, issueId, revision }: InboxActionInput) => {
      const later = BigInt(Date.now() + HOUR_MS);
      switch (kind) {
        case 'mark-read':
          return client.markInboxRead({ boardId, issueId, throughRevision: revision });
        case 'dismiss':
          return client.dismissInboxItem({ boardId, issueId, throughRevision: revision });
        case 'snooze':
          return client.snoozeInboxItem({ boardId, issueId, untilMs: later });
        case 'remind':
          return client.setInboxReminder({ boardId, issueId, remindAtMs: later });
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
