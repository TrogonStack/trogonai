import { useQuery } from '@tanstack/react-query';
import type { board } from '@trogonai/proto';

import { useBoardClient } from '../context';
import { boardKeys } from '../query-keys';

export function useBoardsQuery() {
  const client = useBoardClient();
  return useQuery({
    queryKey: boardKeys.boards(),
    queryFn: async ({ signal }) => (await client.listBoards({}, { signal })).boards,
  });
}

/** The connected board. Callers that need one part of it pass `select`, so they all share one load. */
export function useBoardQuery<T = board.Board>(boardId: string, select?: (loaded: board.Board) => T) {
  const client = useBoardClient();
  return useQuery({
    queryKey: boardKeys.slice(boardId, 'summary'),
    queryFn: ({ signal }) => client.getBoard({ boardId }, { signal }),
    select,
  });
}
