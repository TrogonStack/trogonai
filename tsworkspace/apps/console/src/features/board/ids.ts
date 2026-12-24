const crockford = '0123456789abcdefghjkmnpqrstvwxyz';

// Board accepts client-chosen resource ids only as `<prefix>` plus a lowercase ULID:
// a 48-bit millisecond timestamp and 80 random bits in Crockford base32.
export function newUlid(now = Date.now()): string {
  let time = '';
  let remaining = now;
  for (let index = 0; index < 10; index += 1) {
    time = crockford[remaining % 32] + time;
    remaining = Math.floor(remaining / 32);
  }
  const random = Array.from(crypto.getRandomValues(new Uint8Array(16)), (byte) => crockford[byte % 32]).join('');
  return time + random;
}
