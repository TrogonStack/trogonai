import { useRouter } from '@tanstack/react-router';
import { useMemo } from 'react';

import type { InboxNavigation } from './inbox-screen';

// Destinations owned by other slices (issue detail and the channel inspector). They are plain
// paths pushed on the router history, so this slice does not depend on those slices' route files.
export function useInboxNavigation(boardId: string): InboxNavigation {
  const router = useRouter();
  return useMemo(
    () => ({
      openIssue: (issueId, commentId) => {
        const query = commentId ? `?${new URLSearchParams({ comment: commentId })}` : '';
        router.history.push(`/boards/${encodeURIComponent(boardId)}/issues/${encodeURIComponent(issueId)}${query}`);
      },
      openTask: (threadId, commentId) => {
        const query = new URLSearchParams({ view: 'tasks', thread: threadId });
        if (commentId) query.set('message', commentId);
        router.history.push(`/boards/${encodeURIComponent(boardId)}/channels?${query}`);
      },
    }),
    [boardId, router],
  );
}
