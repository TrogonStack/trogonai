import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import type { CreateSchedule } from '@trogonai/proto';

import { useCurrentProjectId } from '@/features/projects/current-project';

import { useSchedulerService, useSchedulesClient } from './context';
const root = ['schedules'] as const;
/** How often an open screen looks again, so occurrence times stay current. */
export const LIVE_REFRESH_MS = 15_000;

/**
 * A live screen looks again on its own, so it also recovers on its own and a
 * failed look is not retried in a burst. The demo keeps the query defaults.
 */
function useLiveQueryOptions(refresh: boolean) {
  const live = useSchedulerService() !== undefined;
  return live ? { retry: false, refetchInterval: refresh ? LIVE_REFRESH_MS : (false as const) } : {};
}
/** Who the live scheduler acts for. Idle in the demo. */
export function useSchedulerIdentityQuery() {
  const service = useSchedulerService();
  return useQuery({
    queryKey: [...root, 'identity'],
    enabled: service !== undefined,
    queryFn: () => service!.whoAmI(),
    retry: false,
  });
}
/** Pass `refresh: false` where the list is only a count, such as the navigation. */
export function useSchedulesQuery({ refresh = true }: { refresh?: boolean } = {}) {
  const client = useSchedulesClient();
  const project = useCurrentProjectId();
  const live = useLiveQueryOptions(refresh);
  return useQuery({
    ...live,
    queryKey: [...root, project, 'list'],
    enabled: project !== undefined,
    queryFn: () => client.list(),
  });
}
export function useScheduleQuery(id: string) {
  const client = useSchedulesClient();
  const project = useCurrentProjectId();
  const live = useLiveQueryOptions(true);
  return useQuery({
    ...live,
    queryKey: [...root, project, 'detail', id],
    enabled: project !== undefined,
    queryFn: async () => (await client.get(id)) ?? null,
  });
}
export function useCreateSchedule() {
  const client = useSchedulesClient();
  const cache = useQueryClient();
  return useMutation({
    mutationFn: (command: CreateSchedule) => client.create(command),
    onSuccess: () => cache.invalidateQueries({ queryKey: root }),
  });
}
export function useScheduleAction() {
  const client = useSchedulesClient();
  const cache = useQueryClient();
  return useMutation({
    mutationFn: ({ action, id }: { action: 'pause' | 'resume' | 'remove'; id: string }) => client[action](id),
    // A refusal usually means the screen is out of date, so look again either way.
    onSettled: () => cache.invalidateQueries({ queryKey: root }),
  });
}
