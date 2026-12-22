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
