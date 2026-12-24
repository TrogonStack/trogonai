import { useQuery } from '@tanstack/react-query';

import { useBoardClient } from '../context';
import { boardKeys } from '../query-keys';

export interface InsightsRange {
  startDate: string;
  endDate: string;
}

export function useInsightsQuery(boardId: string, range: InsightsRange) {
  const client = useBoardClient();
  return useQuery({
    queryKey: [...boardKeys.slice(boardId, 'insights'), 'report', range.startDate, range.endDate],
    queryFn: ({ signal }) => client.getBoardInsights({ boardId, ...range }, { signal }),
    retry: false,
    refetchOnWindowFocus: false,
  });
}
