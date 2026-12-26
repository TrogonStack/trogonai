const hex = (bytes: Uint8Array) => Array.from(bytes, (byte) => byte.toString(16).padStart(2, '0')).join('');

/**
 * A schedule id its owner may use: the owner's eight bytes, then a fresh
 * unsigned 64-bit big-endian number, written as a UUID. A number is never
 * reused, because the scheduler refuses the id of a removed schedule.
 */
export function ownedScheduleId(
  ownerPrefix: string,
  number: Uint8Array = crypto.getRandomValues(new Uint8Array(8)),
): string {
  const digits = ownerPrefix + hex(number);
  return `sch_${digits.replace(/^(.{8})(.{4})(.{4})(.{4})(.{12})$/, '$1-$2-$3-$4-$5')}`;
}

export function ownsScheduleId(ownerPrefix: string, scheduleId: string): boolean {
  return scheduleId.replace(/^sch_/, '').replaceAll('-', '').startsWith(ownerPrefix);
}
