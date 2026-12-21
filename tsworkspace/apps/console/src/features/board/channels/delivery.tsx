import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';

import type { ComposerFiles } from './attachments';
import { newScheduleId } from './model';
import { signature } from './tab-state';

export type DeliveryMode = 'now' | 'once' | 'repeat';

export interface DeliveryValues {
  mode: DeliveryMode;
  sendAt: string;
  repeatMinutes: string;
  repeatTimes: string;
}

export const sendNow: DeliveryValues = { mode: 'now', sendAt: '', repeatMinutes: '1440', repeatTimes: '2' };

export type ScheduleTarget = { case: 'channel'; value: string } | { case: 'threadId'; value: string };

export interface ScheduleSpec {
  target: ScheduleTarget;
  content: { markdown: string; attachmentIds?: string[] };
  labels: Record<string, string>;
  firstAtMs: bigint;
  everyMs?: bigint;
  times?: number;
}

// The schedule a composer last sent without an acknowledgement, and the exact request it sent.
export interface PendingSchedule {
  signature: string;
  id: string;
}

// Builds a schedule from the composer. A send time already past is accepted only to retry the
// identical request whose acknowledgement was lost, which reuses its schedule ID and the files
// it already uploaded; anything else needs a future time and gets a new ID.
export async function prepareSchedule({
  values,
  target,
  markdown,
  labels,
  files,
  pending,
  now = Date.now(),
}: {
  values: DeliveryValues;
  target: ScheduleTarget;
  markdown: string;
  labels: Record<string, string>;
  files: Pick<ComposerFiles, 'upload' | 'uploadedIds'>;
  pending: PendingSchedule | undefined;
  now?: number;
}): Promise<{ pending: PendingSchedule; spec: ScheduleSpec }> {
  const firstAtMs = values.sendAt ? new Date(values.sendAt).getTime() : Number.NaN;
  if (!Number.isSafeInteger(firstAtMs)) throw new Error('Choose a future send time.');
  const past = firstAtMs <= now;
  const spec: ScheduleSpec = { target, content: { markdown }, labels, firstAtMs: BigInt(firstAtMs) };
  if (values.mode === 'repeat') {
    const minutes = Number(values.repeatMinutes);
    if (!Number.isSafeInteger(minutes) || minutes < 1 || !Number.isSafeInteger(minutes * 60_000)) {
      throw new Error('Enter a positive whole number of minutes.');
    }
    spec.everyMs = BigInt(minutes * 60_000);
    if (values.repeatTimes) {
      const times = Number(values.repeatTimes);
      if (!Number.isInteger(times) || times < 1 || times > 4_294_967_295) {
        throw new Error('Enter a valid total number of deliveries.');
      }
      spec.times = times;
    }
  }
  const attachmentIds = past ? files.uploadedIds() : await files.upload();
  if (attachmentIds === undefined) throw new Error('Choose a future send time.');
  if (attachmentIds.length) spec.content.attachmentIds = attachmentIds;
  const next = signature(spec);
  if (pending?.signature === next) return { pending, spec };
  if (past) throw new Error('Choose a future send time.');
  return { pending: { signature: next, id: newScheduleId() }, spec };
}

const selectClass =
  'border-input bg-card h-8 rounded-lg border px-2 text-[13px] outline-none focus-visible:ring-3 focus-visible:ring-ring/50';

export function DeliveryFields({
  idPrefix,
  label,
  value,
  onChange,
  disabled,
}: {
  idPrefix: string;
  label: string;
  value: DeliveryValues;
  onChange: (next: DeliveryValues) => void;
  disabled?: boolean;
}) {
  const patch = (next: Partial<DeliveryValues>) => onChange({ ...value, ...next });
  return (
    <div className="flex flex-col gap-2">
      <div className="flex flex-col gap-1">
        <Label htmlFor={`${idPrefix}-delivery`}>{label}</Label>
        <select
          id={`${idPrefix}-delivery`}
          className={selectClass}
          value={value.mode}
          disabled={disabled}
          onChange={(event) => patch({ mode: event.target.value as DeliveryMode })}
        >
          <option value="now">Send now</option>
          <option value="once">Schedule once</option>
          <option value="repeat">Repeat</option>
        </select>
      </div>
      {value.mode !== 'now' ? (
        <div className="flex flex-col gap-2">
          <div className="flex flex-col gap-1">
            <Label htmlFor={`${idPrefix}-send-at`}>Send at</Label>
            <Input
              id={`${idPrefix}-send-at`}
              type="datetime-local"
              value={value.sendAt}
              onChange={(event) => patch({ sendAt: event.target.value })}
            />
          </div>
          {value.mode === 'repeat' ? (
            <>
              <div className="flex flex-col gap-1">
                <Label htmlFor={`${idPrefix}-every`}>Repeat every (minutes)</Label>
                <Input
                  id={`${idPrefix}-every`}
                  type="number"
                  min={1}
                  step={1}
                  value={value.repeatMinutes}
                  onChange={(event) => patch({ repeatMinutes: event.target.value })}
                />
              </div>
              <div className="flex flex-col gap-1">
                <Label htmlFor={`${idPrefix}-times`}>Total deliveries</Label>
                <Input
                  id={`${idPrefix}-times`}
                  type="number"
                  min={1}
                  max={4294967295}
                  step={1}
                  value={value.repeatTimes}
                  onChange={(event) => patch({ repeatTimes: event.target.value })}
                />
                <small className="text-muted-foreground text-xs">
                  Leave total deliveries empty to repeat until canceled.
                </small>
              </div>
            </>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}
