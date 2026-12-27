import { useQuery } from '@tanstack/react-query';
import { board } from '@trogonai/proto';
import { useEffect, useRef, type ReactNode } from 'react';

import { Skeleton } from '@/components/ui/skeleton';

import { useBoardClient } from '../context';
import { issueKeys } from './queries';

export function useIssueLocationQuery(boardId: string, issueId: string) {
  const client = useBoardClient();
  return useQuery({
    queryKey: issueKeys.location(boardId, issueId),
    queryFn: ({ signal }) => client.resolveIssueLocation({ boardId, issueId }, { signal }),
  });
}

/**
 * Resolves where an issue lives before showing it, the way the Board page does: an issue opened by
 * number, or one transferred to another board, moves to its current board and ID through `onMoved`.
 * When the location cannot be resolved the children still render and report their own error.
 */
export function IssueLocationGate({
  boardId,
  issueId,
  onMoved,
  children,
}: {
  boardId: string;
  issueId: string;
  onMoved: (location: board.IssueLocation) => void;
  children: ReactNode;
}) {
  const location = useIssueLocationQuery(boardId, issueId);
  const target = location.data;
  const moved = target !== undefined && (target.boardId !== boardId || target.issueId !== issueId);
  const report = useRef(onMoved);
  report.current = onMoved;
  useEffect(() => {
    if (moved) report.current(target);
  }, [moved, target]);
  if (location.isPending || moved) {
    return (
      <div role="status" aria-busy="true">
        <span className="sr-only">Finding issue</span>
        <Skeleton className="h-40 w-full" />
      </div>
    );
  }
  return children;
}
