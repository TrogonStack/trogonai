import type { QueryClient } from '@tanstack/react-query';

// Every Board query key starts with `['board']`, then the board id, then the slice name.
// A slice invalidates only keys under its own prefix: `boardKeys.slice(boardId, 'issues')`.
export const boardKeys = {
  all: ['board'] as const,
  status: () => [...boardKeys.all, 'status'] as const,
  boards: () => [...boardKeys.all, 'boards'] as const,
  board: (boardId: string) => [...boardKeys.all, boardId] as const,
  dashboard: () => [...boardKeys.all, 'dashboard'] as const,
  slice: (boardId: string, slice: string) => [...boardKeys.board(boardId), slice] as const,
};

// A mutation outside the issues slice that changes issues (triage decisions, workflow edits,
// automation moves, issue-thread replies) refreshes the issues slice and the cross-board dashboard,
// so the list, board and detail views never show the state from before the change.
export function invalidateBoardIssues(queryClient: QueryClient, boardId: string) {
  return Promise.all([
    queryClient.invalidateQueries({ queryKey: boardKeys.slice(boardId, 'issues') }),
    queryClient.invalidateQueries({ queryKey: boardKeys.dashboard() }),
  ]);
}
