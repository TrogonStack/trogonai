import { useQuery } from '@tanstack/react-query';

import { useBoardClient } from '../context';
import { boardKeys } from '../query-keys';

export function useBoardsQuery() {
  const client = useBoardClient();
  return useQuery({
    queryKey: boardKeys.boards(),
    queryFn: async ({ signal }) => (await client.listBoards({}, { signal })).boards,
  });
}

/** The connected board, for its name. */
export function useBoardQuery(boardId: string) {
  const client = useBoardClient();
  return useQuery({
    queryKey: boardKeys.slice(boardId, 'summary'),
    queryFn: ({ signal }) => client.getBoard({ boardId }, { signal }),
  });
}
