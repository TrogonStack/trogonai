import { board } from '@trogonai/proto';

import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';

import { failure, useNotify } from './notice';
import { useCancelSchedule, useSchedulesQuery } from './queries';

const stateLabel: Record<number, string> = {
  [board.Schedule_State.PENDING]: 'Pending',
  [board.Schedule_State.DELIVERING]: 'Delivering',
  [board.Schedule_State.FINISHED]: 'Finished',
  [board.Schedule_State.CANCELED]: 'Canceled',
  [board.Schedule_State.ACCESS_REVOKED]: 'Access revoked',
};

export function SchedulesPanel({ boardId }: { boardId: string }) {
  const query = useSchedulesQuery(boardId);
  const cancel = useCancelSchedule(boardId);
  const notify = useNotify();
  // A failed refresh shows no schedules rather than ones that may since have changed.
  const schedules = query.error ? [] : (query.data?.schedules ?? []);
  return (
    <section aria-label="Scheduled messages" className="flex flex-col gap-2">
      <div className="flex items-center justify-between">
        <h3 className="text-sm font-semibold">Scheduled messages</h3>
        <Button size="xs" variant="outline" onClick={() => void query.refetch()}>
          Refresh schedules
        </Button>
      </div>
      {!query.isPending && schedules.length === 0 ? (
        <p className="text-muted-foreground text-[13px]">
          {query.error ? 'Scheduled messages unavailable.' : 'No scheduled messages.'}
        </p>
      ) : null}
      <ul className="flex flex-col gap-2">
        {schedules.map((schedule) => {
          const spec = schedule.spec;
          const target = `${spec?.target.case === 'threadId' ? 'Reply in' : 'New thread in'} ${schedule.channel}`;
          const due = Number(schedule.dueAtMs || spec?.firstAtMs);
          return (
            <li key={schedule.id} className="border-border flex flex-col gap-1 rounded-md border p-2 text-[13px]">
              <div className="flex items-center gap-2">
                <Badge variant="outline">{stateLabel[schedule.state] ?? 'Status unavailable'}</Badge>
                <span className="truncate">{spec?.content?.markdown || 'Scheduled message'}</span>
              </div>
              <p className="text-muted-foreground text-xs">{target}</p>
              {Number.isFinite(due) ? (
                <p className="text-muted-foreground text-xs">{new Date(due).toLocaleString()}</p>
              ) : null}
              {spec?.everyMs ? (
                <p className="text-muted-foreground text-xs">
                  Every {Number(spec.everyMs) / 60_000} minutes
                  {spec.times ? `, ${spec.times} deliveries total` : ', until canceled'}
                </p>
              ) : null}
              {spec?.content?.attachments.length ? (
                <ul aria-label="Attachments" className="text-muted-foreground text-xs">
                  {spec.content.attachments.map((file) => (
                    <li key={file.id}>{file.name}</li>
                  ))}
                </ul>
              ) : null}
              {schedule.state === board.Schedule_State.PENDING ? (
                <Button
                  size="xs"
                  variant="outline"
                  aria-label={`Cancel schedule ${spec?.content?.markdown.split('\n')[0] || schedule.id}`}
                  disabled={cancel.isPending}
                  onClick={() =>
                    cancel.mutate(schedule.id, {
                      onSuccess: () => notify('Schedule canceled.'),
                      onError: (error) => notify(failure(error), true),
                    })
                  }
                >
                  Cancel schedule
                </Button>
              ) : null}
            </li>
          );
        })}
      </ul>
    </section>
  );
}
