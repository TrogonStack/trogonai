import { create } from '@bufbuild/protobuf';
import { render, screen } from '@testing-library/react';
import { board } from '@trogonai/proto';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { notifyEvents } from './channel-inspector';
import { Markdown } from './markdown';
import {
  isNewer,
  labelMap,
  permissionChoiceLabel,
  readPositions,
  reactionGlyph,
  sandboxTerminalRef,
  savePositions,
  taskIds,
  taskStatusAllowed,
  unreadKey,
} from './model';
import { parseChannelsSearch } from './search';
import { message, thread } from './test-support';

describe('markdown', () => {
  it('renders blocks and inline formatting', () => {
    render(<Markdown source={'# Title\n\nA *soft* `code` line\n\n- one\n- two\n\n> quoted\n\n```\nraw <b>\n```'} />);
    expect(screen.getByText('Title')).toHaveClass('font-semibold');
    expect(screen.getByText('soft').tagName).toBe('EM');
    expect(screen.getByText('code').tagName).toBe('CODE');
    expect(screen.getAllByRole('listitem')).toHaveLength(2);
    expect(screen.getByText('raw <b>')).toBeInTheDocument();
  });

  it('never renders unsafe links or raw html', () => {
    const { container } = render(
      <Markdown source={'[bad](javascript:alert(1)) <img src=x onerror=alert(1)> [ok](mailto:a@b.co)'} />,
    );
    expect(container.querySelector('img')).toBeNull();
    expect(screen.queryByRole('link', { name: 'bad' })).toBeNull();
    expect(screen.getByRole('link', { name: 'ok' })).toHaveAttribute('href', 'mailto:a@b.co');
  });
});

describe('model helpers', () => {
  it('parses label lines', () => {
    expect(labelMap('a=1\n b = two \n\n')).toEqual({ a: '1', b: 'two' });
    expect(() => labelMap('nope')).toThrow('key=value');
    expect(() => labelMap('=x')).toThrow();
    expect(() => labelMap('k=')).toThrow();
  });

  it('parses task ids without duplicates', () => {
    const id = '01arz3ndektsv4rrffq69g5fav';
    expect(taskIds(`#${id}, tsk_${id}\n #tsk_${id} ${id}`)).toEqual([`tsk_${id}`]);
    expect(taskIds(' , ')).toEqual([]);
  });

  it.each([
    '#',
    'tsk_',
    'tsk_81arz3ndektsv4rrffq69g5fav',
    '01arz3ndektsv4rrffq69g5fai',
    'thr_01arz3ndektsv4rrffq69g5fav',
  ])('rejects malformed dependency %s', (id) => {
    expect(() => taskIds(`tsk_01arz3ndektsv4rrffq69g5fav, ${id}`)).toThrow('task ID');
  });

  it('parses terminal refs strictly', () => {
    expect(sandboxTerminalRef('sandbox-terminal:l1:t1')).toEqual({ leaseId: 'l1', terminalId: 't1' });
    expect(sandboxTerminalRef('sandbox-terminal:l1:t1:extra')).toBeUndefined();
    expect(sandboxTerminalRef('x')).toBeUndefined();
  });

  it('labels permission choices by scope', () => {
    const option = (kind: string, label: string) =>
      create(board.TaskPermissionOptionSchema, { optionId: 'o', kind, label });
    expect(permissionChoiceLabel(option('allow_once', 'Allow'))).toBe('Allow once · Allow');
    expect(permissionChoiceLabel(option('allow_once', 'Allow once'))).toBe('Allow once');
    expect(permissionChoiceLabel(option('weird', 'X'))).toBe('Unknown scope · X');
  });

  it('knows reaction glyphs and falls back to the id', () => {
    expect(reactionGlyph('rocket')).not.toBe('rocket');
    expect(reactionGlyph('custom')).toBe('custom');
  });

  it('gates status actions on lease ownership and access', () => {
    const lease = { holder: 'alice', epoch: 1n, expiresAtMs: BigInt(Date.now() + 60_000) };
    const make = (holder: string) =>
      thread('t', [message('m', 'x')], {
        task: create(board.TaskSchema, { state: 'claimed', lease: { ...lease, holder } }),
        taskAccess: create(board.TaskLeaseAccessSchema, { canComplete: true, canBlock: true, canCancel: true }),
      });
    expect(taskStatusAllowed('complete', make('alice'), 'alice')).toBe(true);
    expect(taskStatusAllowed('complete', make('bob'), 'alice')).toBe(false);
    expect(taskStatusAllowed('block', make('bob'), 'alice')).toBe(false);
    expect(taskStatusAllowed('cancel', make('bob'), 'alice')).toBe(true);
    expect(taskStatusAllowed('reopen', make('alice'), 'alice')).toBe(false);
    expect(taskStatusAllowed('cancel', thread('t', []), 'alice')).toBe(false);
  });
});

describe('unread storage', () => {
  beforeEach(() => localStorage.clear());

  it('round trips positions and drops malformed ones', () => {
    const key = unreadKey('b', 'v');
    savePositions(key, { a: '3' });
    expect(readPositions(key)).toEqual({ a: '3' });
    localStorage.setItem(key, JSON.stringify({ a: '3', b: 'x', c: 4 }));
    expect(readPositions(key)).toEqual({ a: '3' });
    localStorage.setItem(key, 'not json');
    expect(readPositions(key)).toEqual({});
  });

  it('compares positions', () => {
    expect(isNewer(5n, '4')).toBe(true);
    expect(isNewer(4n, '4')).toBe(false);
    expect(isNewer(undefined, undefined)).toBe(false);
  });
});

describe('parseChannelsSearch', () => {
  it('keeps valid fields and drops the rest', () => {
    expect(
      parseChannelsSearch({
        channel: 'general',
        view: 'tasks',
        label: ['a=b', ''],
        taskLabel: 'x',
        channelOnly: 'true',
        taskState: 'nonsense',
        thread: 5,
      }),
    ).toEqual({ channel: 'general', view: 'tasks', label: ['a=b'], taskLabel: ['x'], channelOnly: true });
    expect(parseChannelsSearch({ view: 'bogus' })).toEqual({});
  });
});

describe('notifyEvents', () => {
  const created: { title: string; options: NotificationOptions; onclick?: () => void; close: () => void }[] = [];

  beforeEach(() => {
    created.length = 0;
    class FakeNotification {
      static permission = 'granted';
      onclick?: () => void;
      close = vi.fn();
      constructor(
        public title: string,
        public options: NotificationOptions,
      ) {
        created.push(this);
      }
    }
    vi.stubGlobal('Notification', FakeNotification);
    window.focus = vi.fn();
  });
  afterEach(() => vi.unstubAllGlobals());

  const posted = (id: string, extra: Record<string, unknown> = {}) =>
    create(board.EventSchema, {
      kind: 'message.posted',
      threadId: 't-1',
      channel: 'general',
      message: message(id, 'hi @alice\nsecond line', { author: 'bob', mentions: ['alice'], ...(extra as object) }),
    });

  it('notifies once for a mention and opens the message on click', () => {
    const open = vi.fn();
    notifyEvents([posted('n-1'), posted('n-1')], 'b', 'alice', open);
    expect(created).toHaveLength(1);
    expect(created[0]).toMatchObject({ title: 'bob in #general', options: { body: 'hi @alice' } });
    created[0]!.onclick?.();
    expect(open).toHaveBeenCalledWith('t-1', 'n-1');
  });

  it('ignores own messages, unmentioned messages and missing permission', () => {
    const open = vi.fn();
    notifyEvents([posted('n-2', { author: 'alice' }), posted('n-3', { mentions: [] })], 'b', 'alice', open);
    expect(created).toHaveLength(0);
    (window.Notification as unknown as { permission: string }).permission = 'denied';
    notifyEvents([posted('n-4')], 'b', 'alice', open);
    expect(created).toHaveLength(0);
  });

  it('notifies for a permission request once per request', () => {
    const event = create(board.EventSchema, {
      kind: 'task.permission_requested',
      threadId: 't-9',
      task: { permission: { requestId: 'r-1', epoch: 2n } },
    });
    const open = vi.fn();
    notifyEvents([event, event], 'b', 'alice', open);
    expect(created).toHaveLength(1);
    expect(created[0]!.title).toBe('Agent permission requested');
    created[0]!.onclick?.();
    expect(open).toHaveBeenCalledWith('t-9');
  });
});
