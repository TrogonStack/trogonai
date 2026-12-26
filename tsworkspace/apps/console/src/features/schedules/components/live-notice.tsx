import { UserRoundCheckIcon } from 'lucide-react';

import { useSchedulerIdentityQuery } from '../queries';

/**
 * Whose schedules a live screen shows. The scheduler knows people, not
 * projects, so this says so instead of implying the current project owns them.
 */
export function LiveScheduleNotice() {
  const identity = useSchedulerIdentityQuery();
  if (!identity.data || identity.error) return null;
  return (
    <div role="note" className="text-muted-foreground flex items-start gap-2 text-[13px]">
      <UserRoundCheckIcon className="mt-0.5 size-4 shrink-0" aria-hidden="true" />
      <p>
        {/* The Console names its operator from configuration, so this must not read as the name they signed in with. */}
        {identity.data.source === 'operator'
          ? 'Signed in as the operator of this Console. The scheduler knows you as '
          : 'Signed in as '}
        <span className="text-foreground font-medium">{identity.data.principalId}</span>
        {identity.data.source === 'local-override' ? ' (local development override)' : null}. Schedules belong to you,
        not to a project, so every project shows the same ones.
      </p>
    </div>
  );
}
