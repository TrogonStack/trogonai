// Every Board query key starts with `['board']`, then the board id, then the slice name.
// A slice invalidates only keys under its own prefix: `boardKeys.slice(boardId, 'issues')`.
export const boardKeys = {
  all: ['board'] as const,
  status: () => [...boardKeys.all, 'status'] as const,
  boards: () => [...boardKeys.all, 'boards'] as const,
  board: (boardId: string) => [...boardKeys.all, boardId] as const,
  slice: (boardId: string, slice: string) => [...boardKeys.board(boardId), slice] as const,
};
