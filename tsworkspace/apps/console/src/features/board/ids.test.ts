import { describe, expect, it } from 'vitest';

import { newUlid } from './ids';

// The shape Board's valid_prefixed_ulid accepts after the prefix.
const ulid = /^[0-7][0-9a-hjkmnp-tv-z]{25}$/;

describe('newUlid', () => {
  it('writes a lowercase ULID Board accepts', () => {
    expect(newUlid()).toMatch(ulid);
    expect(newUlid(2 ** 48 - 1)).toMatch(ulid);
  });

  // 01ARZ3NDEK is the timestamp part of the ULID specification's example id.
  it('encodes the timestamp first so ids sort by creation time', () => {
    expect(newUlid(0).slice(0, 10)).toBe('0000000000');
    expect(newUlid(1_469_922_850_259).slice(0, 10)).toBe('01arz3ndek');
  });

  it('draws fresh random bits for every id', () => {
    expect(newUlid(0)).not.toBe(newUlid(0));
  });
});
