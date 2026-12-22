import { useQuery } from '@tanstack/react-query';

import { useBoardClient } from '../context';
import { boardKeys } from '../query-keys';

export function useIssuesQuery(boardId: string) {
  const client = useBoardClient();
  return useQuery({
    queryKey: [...boardKeys.slice(boardId, 'issues'), 'list'],
    queryFn: async ({ signal }) => (await client.listIssues({ boardId }, { signal })).issues,
  });
}
