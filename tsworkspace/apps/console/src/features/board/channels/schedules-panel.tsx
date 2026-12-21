import { board } from '@trogonai/proto';

import { FaultAlert } from '@/components/fault-alert';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';

import { formatTime } from './model';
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
  const schedules = query.data?.schedules ?? [];
  return (
    <section aria-label="Scheduled messages" className="flex flex-col gap-2">
      <div className="flex items-center justify-between">
        <h3 className="text-sm font-semibold">Scheduled messages</h3>
        <Button size="xs" variant="outline" onClick={() => void query.refetch()}>
          Refresh schedules
        </Button>
      </div>
      {query.error ? <FaultAlert error={query.error} title="Could not load schedules" /> : null}
      {!query.error && !query.isPending && schedules.length === 0 ? (
        <p className="text-muted-foreground text-[13px]">No scheduled messages.</p>
      ) : null}
      <ul className="flex flex-col gap-2">
        {schedules.map((schedule) => {
          const spec = schedule.spec;
          const target =
            spec?.target.case === 'threadId'
              ? `thread ${spec.target.value}`
              : `#${spec?.target.value ?? schedule.channel}`;
          const open =
            schedule.state === board.Schedule_State.PENDING || schedule.state === board.Schedule_State.DELIVERING;
          return (
            <li key={schedule.id} className="border-border flex flex-col gap-1 rounded-md border p-2 text-[13px]">
              <div className="flex items-center gap-2">
                <Badge variant="outline">{stateLabel[schedule.state] ?? 'Unknown'}</Badge>
                <span className="truncate">{spec?.content?.markdown.split('\n')[0] || 'Message'}</span>
              </div>
              <p className="text-muted-foreground text-xs">
                {target}
                {schedule.dueAtMs !== undefined ? ` · next ${formatTime(schedule.dueAtMs)}` : ''}
                {spec?.everyMs !== undefined ? ` · every ${Number(spec.everyMs) / 60_000} min` : ''}
                {spec?.times !== undefined
                  ? ` · ${String(schedule.delivered)} of ${spec.times} delivered`
                  : ` · ${String(schedule.delivered)} delivered`}
              </p>
              {spec?.content?.attachments.length ? (
                <ul aria-label="Attachments" className="text-muted-foreground text-xs">
                  {spec.content.attachments.map((file) => (
                    <li key={file.id}>{file.name}</li>
                  ))}
                </ul>
              ) : null}
              {open ? (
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
