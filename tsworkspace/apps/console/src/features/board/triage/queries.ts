import { useMutation, useQueries, useQuery, useQueryClient } from '@tanstack/react-query';
import type { board } from '@trogonai/proto';

import { useBoardClient } from '../context';
import { boardKeys, invalidateBoardIssues } from '../query-keys';

export type TriageView = 'active' | 'unassigned' | 'snoozed' | 'all';

export const triageViews: readonly { value: TriageView; label: string }[] = [
  { value: 'active', label: 'Active' },
  { value: 'unassigned', label: 'Unassigned' },
  { value: 'snoozed', label: 'Snoozed' },
  { value: 'all', label: 'All entries' },
];

export function useTriageQuery(boardId: string, view: TriageView) {
  const client = useBoardClient();
  return useQuery({
    queryKey: [...boardKeys.slice(boardId, 'triage'), 'entries', view],
    queryFn: async ({ signal }) => (await client.listIssueTriage({ boardId, view }, { signal })).entries,
    retry: false,
  });
}

// The queue shows `#number title` for each entry and falls back to the stable issue id when the
// issue cannot be read.
export function useTriageIssues(boardId: string, entries: readonly board.IssueTriageEntry[]) {
  const client = useBoardClient();
  const results = useQueries({
    queries: entries.map((entry) => ({
      queryKey: [...boardKeys.slice(boardId, 'triage'), 'issue', entry.issueId],
      queryFn: ({ signal }: { signal: AbortSignal }) =>
        client.getIssue({ boardId, issueId: entry.issueId }, { signal }),
      retry: false,
    })),
  });
  return new Map(entries.map((entry, index) => [entry.id, results[index]?.data] as const));
}

export type TriageDecision =
  | { action: 'take' }
  | { action: 'reassign'; reviewer: string }
  | { action: 'accept'; classification: string; assignee: string }
  | { action: 'decline'; reason: string }
  | { action: 'snooze'; minutes: number }
  | { action: 'duplicate'; target: string };

export function useTriageAction(boardId: string) {
  const client = useBoardClient();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: async ({ entry, decision }: { entry: board.IssueTriageEntry; decision: TriageDecision }) => {
      const base = { boardId, entryId: entry.id, ifRevision: entry.revision };
      switch (decision.action) {
        case 'take':
          return client.takeIssueTriage(base);
        case 'reassign':
          return client.reassignIssueTriage({ ...base, reviewer: decision.reviewer });
        case 'accept':
          return client.acceptIssueTriage({
            ...base,
            classification: decision.classification,
            assignee: decision.assignee,
          });
        case 'decline':
          return client.declineIssueTriage({ ...base, reason: decision.reason });
        case 'snooze':
          return client.snoozeIssueTriage({
            ...base,
            untilMs: BigInt(Math.round(Date.now() + decision.minutes * 60_000)),
          });
        case 'duplicate':
          return client.duplicateIssueTriage({ ...base, target: decision.target });
      }
    },
    // A triage decision changes the issue and what the reviewer's inbox shows, so all three caches are refreshed.
    onSuccess: () =>
      Promise.all([
        queryClient.invalidateQueries({ queryKey: boardKeys.slice(boardId, 'triage') }),
        queryClient.invalidateQueries({ queryKey: boardKeys.slice(boardId, 'inbox') }),
        invalidateBoardIssues(queryClient, boardId),
      ]),
  });
}
