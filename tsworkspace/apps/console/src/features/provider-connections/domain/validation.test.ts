import { describe, expect, it } from 'vitest';

import { isValidBaseUrl } from './validation';

describe('isValidBaseUrl', () => {
  it.each(['https://api.example.invalid', 'https://api.example.invalid/v1/'])('accepts %s', (url) => {
    expect(isValidBaseUrl(url)).toBe(true);
  });

  it.each([
    'https://api.example .invalid/v1',
    'https://api.example.invalid/v 1',
    'https://api.example.invalid/v1\r\nX-Injected: 1',
    'https://api.example.invalid/v1\t',
    'https://api.example.invalid/v1?key=secret',
  ])('rejects %j', (url) => {
    expect(isValidBaseUrl(url)).toBe(false);
  });
});
