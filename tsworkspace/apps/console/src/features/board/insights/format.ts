export function isoDay(date: Date): string {
  return date.toISOString().slice(0, 10);
}

// Default report range: the current UTC day, with the end date exclusive.
export function utcDayRange(now = new Date()): { start: string; end: string } {
  const start = new Date(Date.UTC(now.getUTCFullYear(), now.getUTCMonth(), now.getUTCDate()));
  const end = new Date(start);
  end.setUTCDate(end.getUTCDate() + 1);
  return { start: isoDay(start), end: isoDay(end) };
}

export function formatDuration(milliseconds: number): string {
  const minutes = Math.round(milliseconds / 60_000);
  if (minutes < 60) return `${minutes} min`;
  const hours = Math.floor(minutes / 60);
  const remainder = minutes % 60;
  return remainder ? `${hours} h ${remainder} min` : `${hours} h`;
}

export function formatTime(milliseconds: number): string {
  return new Date(milliseconds)
    .toISOString()
    .replace('T', ' ')
    .replace(/(?:\.000)?Z$/, ' UTC');
}

export const exclusionLabels = {
  missing_start: 'Missing start',
  inconsistent_timestamps: 'Inconsistent timestamps',
  reopened: 'Reopened',
  not_planned: 'Not planned',
  duplicate: 'Duplicate',
} as const;

export type ExclusionReason = keyof typeof exclusionLabels;
export const exclusionReasons = Object.keys(exclusionLabels) as ExclusionReason[];
