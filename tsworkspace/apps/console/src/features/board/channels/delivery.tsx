import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';

export type DeliveryMode = 'now' | 'once' | 'repeat';

export interface DeliveryValues {
  mode: DeliveryMode;
  sendAt: string;
  repeatMinutes: string;
  repeatTimes: string;
}

export const sendNow: DeliveryValues = { mode: 'now', sendAt: '', repeatMinutes: '1440', repeatTimes: '2' };

export interface Timing {
  firstAtMs: bigint;
  everyMs?: bigint;
  times?: number;
}

// `undefined` means send now. Anything else must be a valid future time with a sound repeat.
export function deliveryTiming(values: DeliveryValues, now = Date.now()): Timing | undefined {
  if (values.mode === 'now') return undefined;
  const first = new Date(values.sendAt).getTime();
  if (!values.sendAt || Number.isNaN(first)) throw new Error('Choose when to send.');
  if (first <= now) throw new Error('Choose a time in the future.');
  if (values.mode === 'once') return { firstAtMs: BigInt(first) };
  const minutes = Number(values.repeatMinutes);
  if (!Number.isSafeInteger(minutes) || minutes < 1) throw new Error('Repeat every at least one minute.');
  const timing: Timing = { firstAtMs: BigInt(first), everyMs: BigInt(minutes) * 60_000n };
  if (values.repeatTimes.trim() !== '') {
    const times = Number(values.repeatTimes);
    if (!Number.isInteger(times) || times < 1 || times > 4294967295) {
      throw new Error('Total deliveries must be between 1 and 4294967295.');
    }
    timing.times = times;
  }
  return timing;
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
