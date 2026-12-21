import { expect, it } from 'vitest';

import { browser, fixture, json } from './testing/local-backend';

const path = '/auth/chatgpt/ledger';
const id = 'x'.repeat(43);
const body = 'slot=personal&connectionId=' + id;
const row = {
  source: 'CONNECTION_AUDIT',
  position: '9007199254740993',
  event: 'ConnectionUseCompleted',
  occurredAt: '2026-12-17T14:13:12.123456789Z',
  operation: 'responses',
  httpStatus: 429,
  outcome: 'provider_rate_limited',
};

it('reads a bounded page directly from the bound backend with no status, key check or discovery', async () => {
  const page = { total: 37, events: [row], next: 'older' };
  const { send, calls } = await fixture((_, res) => json(res, page));
  const chat = await send(path, { cookie: browser + '; unrelated=ignored', body });
  expect(chat.data).toEqual(page);
  expect(chat.headers['cache-control']).toBe('no-store');
  const router = '__Host-trogonai-router-8443=' + 'r'.repeat(43);
  const next = 'slot=default&connectionId=' + id + '&cursor=older';
  const key = await send('/auth/provider/ledger', { cookie: router, body: next });
  expect(key.data).toEqual(page);
  expect(calls).toMatchObject([
    { path, body, cookie: browser },
    { path: '/auth/provider/ledger', body: next, cookie: router },
  ]);
});

it('rejects unknown and duplicate fields, foreign origins and invalid slots before reading history', async () => {
  const { send, calls } = await fixture((_, res) => res.writeHead(500).end());
  for (const invalid of [
    body + '&slot=work',
    body + '&secret=extra',
    body + '&cursor=',
    body + '&cursor=' + 'x'.repeat(513),
    body.slice(0, -1),
    body.replace('personal', 'default'),
  ]) {
    expect((await send(path, { cookie: browser, body: invalid })).status).toBe(400);
  }
  expect((await send('/auth/provider/ledger', { body, cookie: browser })).status).toBe(400);
  expect((await send(path, { body })).status).toBe(403);
  expect((await send(path, { body, cookie: browser, origin: 'https://other.example' })).status).toBe(403);
  expect((await send(path + '?cursor=example', { body, cookie: browser })).status).toBe(404);
  expect((await send(path, { body, method: 'GET', cookie: browser })).status).toBe(404);
  expect(calls).toHaveLength(0);
});

it('never relays backend diagnostics, redirects, cookies or unexpected event data', async () => {
  const replies = [
    { ...row, payload: 'private' },
    { ...row, event: 'private diagnostic' },
    { ...row, correlation: 'unhashed' },
    { ...row, outcome: 'private detail' },
    { ...row, source: 'OTHER' },
  ];
  const { send } = await fixture((_, res) => {
    if (replies.length) return json(res, { total: 1, events: [replies.shift()] });
    res.setHeader('location', '/private');
    res.setHeader('set-cookie', 'private');
    return json(res, { error: 'private' }, 409);
  });
  for (const expected of [503, 503, 503, 503, 503, 409]) {
    const result = await send(path, { body, cookie: browser });
    expect(result.status).toBe(expected);
    expect(result.text).toBe('');
    expect(result.headers.location).toBeUndefined();
    expect(result.headers['set-cookie']).toBeUndefined();
  }
});
