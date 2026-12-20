import { Badge } from '@/components/ui/badge';

import { useUnreadCount } from './queries';

// Count of unread attention items for the board's Inbox link. The shared Board layout can render it
// next to the Inbox link. It renders nothing while the count is zero, loading, or failed.
export function InboxBadge({ boardId }: { boardId: string }) {
  const count = useUnreadCount(boardId);
  if (count === 0) return null;
  return (
    <Badge variant="secondary" aria-label={`${count} unread`}>
      {count}
    </Badge>
  );
}
