import { create } from '@bufbuild/protobuf';
import { board } from '@trogonai/proto';
import { describe, expect, it } from 'vitest';

import { localMidnight, serverNow } from './clock';
import { actorOf, formatAgo, formatElapsed, initialsOf, messageSummary } from './model';

const message = (markdown: string) => create(board.MessageSchema, { content: { markdown } });

describe('agents model', () => {
  it('formats elapsed and past times', () => {
    expect(formatElapsed(0)).toBe('0s');
    expect(formatElapsed(-5000)).toBe('0s');
    expect(formatElapsed(74_000)).toBe('1m 14s');
    expect(formatElapsed(3_600_000)).toBe('1h');
    expect(formatElapsed(90_061_000)).toBe('1d 1h');
    expect(formatAgo(400)).toBe('just now');
    expect(formatAgo(385_000)).toBe('6m ago');
  });

  it('calls an actor a person only when no agent profile is in use', () => {
    expect(actorOf({ id: 'ana', workload: false }).person).toBe(true);
    expect(actorOf({ id: 'ana+scout', name: 'scout', workload: false }).person).toBe(false);
    expect(actorOf({ id: 'ci', workload: true }).person).toBe(false);
  });

  it('summarizes a message without its markdown and cuts a long body', () => {
    expect(messageSummary(message('\n## Fix `a_b` in [the docs](https://x.test)\n\n- one\n- **two**'))).toEqual({
      title: 'Fix a_b in the docs',
      excerpt: 'one two',
    });
    expect(messageSummary(message('')).title).toBe('Untitled task');
    expect(messageSummary(undefined).title).toBe('Untitled task');
    expect(messageSummary(message(`Title\n${'x'.repeat(900)}`)).excerpt).toHaveLength(201);
  });

  it('takes initials from a name or an id', () => {
    expect(initialsOf('Happy Builder')).toBe('HB');
    expect(initialsOf('codex-worker-2')).toBe('CW');
    expect(initialsOf('Émile')).toBe('É');
    expect(initialsOf('...')).toBe('');
  });

  it('adds only local time passed to the server time', () => {
    const clock = { asOfMs: 9_000_000, receivedAtMs: 1000 };
    expect(serverNow(clock, 3000)).toBe(9_002_000);
    expect(serverNow(clock, 0)).toBe(9_000_000);
  });

  it('finds local midnight', () => {
    expect(localMidnight(new Date(2026, 2, 8, 17, 30).getTime())).toBe(new Date(2026, 2, 8).getTime());
  });
});
