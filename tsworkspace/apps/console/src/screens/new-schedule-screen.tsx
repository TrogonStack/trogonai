import { useNavigate } from '@tanstack/react-router';

import { BackLink } from '@/components/back-link';
import { FaultAlert } from '@/components/fault-alert';
import { PageHeader } from '@/components/page-header';
import { Skeleton } from '@/components/ui/skeleton';
import { LiveScheduleNotice } from '@/features/schedules/components/live-notice';
import { ScheduleForm } from '@/features/schedules/components/schedule-form';
import { useSchedulerService } from '@/features/schedules/context';
import type { ScheduleDraft } from '@/features/schedules/draft';
import { commandFromDraft } from '@/features/schedules/model';
import { useCreateSchedule, useSchedulerIdentityQuery } from '@/features/schedules/queries';

export function NewScheduleScreen() {
  const live = useSchedulerService() !== undefined;
  const identity = useSchedulerIdentityQuery();
  const mutation = useCreateSchedule();
  const navigate = useNavigate();
  const form = {
    pending: mutation.isPending,
    error: mutation.error,
    onSubmit: async (draft: ScheduleDraft) => {
      try {
        const row = await mutation.mutateAsync(commandFromDraft(draft));
        await navigate({ to: '/schedules/$scheduleId', params: { scheduleId: row.scheduleId } });
      } catch {
        /* Mutation owns the visible error state. */
      }
    },
  };
  return (
    <div className="flex flex-col gap-6">
      <BackLink to="/schedules">All schedules</BackLink>
      <PageHeader
        eyebrow="Automation"
        title="Create schedule"
        description="Configure timing, delivery and message content. Definitions are fixed after creation; pause, resume or remove them later."
      />
      {!live ? (
        <ScheduleForm {...form} />
      ) : identity.data ? (
        <>
          <LiveScheduleNotice />
          <ScheduleForm key={identity.data.scheduleIdPrefix} identity={identity.data} {...form} />
        </>
      ) : identity.error ? (
        <FaultAlert error={identity.error} title="Could not prepare the form" />
      ) : (
        <div role="status" aria-label="Loading schedule form">
          <Skeleton className="h-72" />
        </div>
      )}
    </div>
  );
}
