import { useQueryClient } from '@tanstack/react-query';
import type { board } from '@trogonai/proto';
import { RefreshCwIcon } from 'lucide-react';

import { TableEmptyState } from '@/components/data-table';
import { FaultAlert } from '@/components/fault-alert';
import { PageHeader } from '@/components/page-header';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Card, CardContent } from '@/components/ui/card';
import { Skeleton } from '@/components/ui/skeleton';

import { inboxKey, inboxTarget, useInboxAction, useInboxQuery, type InboxActionKind } from './queries';

const reasonLabels: Record<string, string> = {
  mention: 'Mentioned',
  assignment: 'Assigned',
  review_request: 'Review requested',
  subscription: 'Subscribed',
  reminder: 'Reminder',
};

export const reasonLabel = (kind: string) => reasonLabels[kind] ?? kind;

export interface InboxNavigation {
  openIssue: (issueId: string, commentId?: string) => void;
  openTask: (threadId: string, commentId?: string) => void;
}

const actions: readonly { kind: InboxActionKind; label: string }[] = [
  { kind: 'mark-read', label: 'Mark read' },
  { kind: 'dismiss', label: 'Dismiss' },
  { kind: 'snooze', label: 'Snooze 1 hour' },
  { kind: 'remind', label: 'Remind me' },
];

function InboxRow({
  boardId,
  item,
  navigation,
}: {
  boardId: string;
  item: board.InboxItem;
  navigation: InboxNavigation;
}) {
  const action = useInboxAction(boardId);
  const issueId = item.issueId;
  const taskOnly = issueId === undefined;
  const permission =
    item.threadId !== '' &&
    item.reasons.some((reason) => reason.kind === 'review_request' && reason.sourceId.startsWith('permission:'));
  const open = () => {
    if (issueId === undefined) navigation.openTask(item.threadId, item.commentId);
    else navigation.openIssue(issueId, item.commentId);
  };
  return (
    <li className="border-border flex flex-col gap-2 border-b px-4 py-3 last:border-0">
      <button
        type="button"
        aria-label={`Open ${item.title}`}
        className="text-foreground hover:text-primary-ink w-fit text-left text-[13px] font-medium hover:underline"
        onClick={open}
      >
        {item.title}
      </button>
      <p className="flex flex-wrap gap-1">
        {item.reasons.map((reason, index) => (
          <Badge key={`${reason.kind}-${index}`} variant="outline">
            {reasonLabel(reason.kind)}
          </Badge>
        ))}
      </p>
      {item.preview ? <p className="text-muted-foreground text-xs">{item.preview}</p> : null}
      <div className="flex flex-wrap gap-2">
        {permission && !taskOnly ? (
          <Button
            type="button"
            size="sm"
            variant="outline"
            onClick={() => navigation.openTask(item.threadId, item.commentId)}
          >
            Review permission
          </Button>
        ) : null}
        {actions.map(({ kind, label }) => (
          <Button
            key={kind}
            type="button"
            size="sm"
            variant="outline"
            disabled={action.isPending && action.variables.kind === kind}
            onClick={() => action.mutate({ kind, target: inboxTarget(item), revision: item.revision })}
          >
            {label}
          </Button>
        ))}
      </div>
      {action.error ? <FaultAlert error={action.error} title="Could not update the inbox item" /> : null}
    </li>
  );
}

export function InboxScreen({ boardId, navigation }: { boardId: string; navigation: InboxNavigation }) {
  const query = useInboxQuery(boardId);
  const queryClient = useQueryClient();
  const unread = query.isSuccess ? Number(query.data.unreadCount) : 0;
  // Refresh drops what was on screen first, so a failed refresh never leaves stale attention behind.
  const refresh = () => void queryClient.resetQueries({ queryKey: inboxKey(boardId) });
  return (
    <div className="flex flex-col gap-6">
      <PageHeader
        eyebrow="Board"
        title="Inbox"
        actions={
          <Button type="button" variant="outline" onClick={refresh}>
            <RefreshCwIcon aria-hidden="true" />
            Refresh
          </Button>
        }
      />
      {query.error ? (
        <FaultAlert error={query.error} title="Could not load the inbox" />
      ) : query.isPending ? (
        <div role="status" aria-busy="true" className="flex flex-col gap-2">
          <span className="sr-only">Loading the inbox</span>
          <Skeleton className="h-16 w-full" />
          <Skeleton className="h-16 w-full" />
        </div>
      ) : (
        <>
          <p role="status" className="text-muted-foreground text-sm">
            {unread} {unread === 1 ? 'unread item' : 'unread items'}
          </p>
          {query.data.items.length === 0 ? (
            <Card>
              <CardContent>
                <TableEmptyState
                  title="No unread attention."
                  message="Mentions, assignments and review requests appear here."
                />
              </CardContent>
            </Card>
          ) : (
            <Card>
              <ul aria-label="Inbox items">
                {query.data.items.map((item) => (
                  <InboxRow
                    key={item.issueId ?? `thread:${item.threadId}`}
                    boardId={boardId}
                    item={item}
                    navigation={navigation}
                  />
                ))}
              </ul>
            </Card>
          )}
        </>
      )}
    </div>
  );
}
