import { fireEvent, render, screen } from '@testing-library/react';
import { expect, it, vi } from 'vitest';

import type { ChannelPost, ChannelSnapshot } from './channel-client';
import { MemberChannelFlow } from './member-channel-flow';

function post(overrides: Partial<ChannelPost> = {}): ChannelPost {
  return {
    revision: 5n,
    messageId: 'msg-1',
    sender: 'agent:quinn',
    text: 'Ship the patch',
    mentions: [],
    ...overrides,
  };
}

function snapshot(overrides: Partial<ChannelSnapshot> = {}): ChannelSnapshot {
  return {
    revision: 9n,
    joined: true,
    archived: false,
    cursor: 2n,
    posts: [post({ sender: 'agent:remy', text: 'From remy', mentions: [] })],
    ...overrides,
  };
}

function renderFlow(
  overrides: {
    focus?: string;
    channelId?: string;
    snapshot?: ChannelSnapshot;
    onOpen?: () => void;
  } = {},
) {
  const onOpen = overrides.onOpen ?? vi.fn();
  const view = render(
    <MemberChannelFlow
      focus={overrides.focus ?? 'remy'}
      channelId={overrides.channelId ?? 'releases'}
      snapshot={overrides.snapshot ?? snapshot()}
      onOpen={onOpen}
    />,
  );
  return { ...view, onOpen };
}

it('returns null when the reader is not joined', () => {
  const { container } = renderFlow({
    snapshot: snapshot({
      joined: false,
      cursor: 0n,
      posts: [post({ sender: 'agent:remy', text: 'Secret body', mentions: ['agent:remy'] })],
    }),
  });
  expect(container).toBeEmptyDOMElement();
});

it('returns null when the joined page has no exact principal matches', () => {
  const { container } = renderFlow({
    focus: 'remy',
    snapshot: snapshot({
      posts: [
        post({ sender: 'agent:quinn', text: 'Hello remy', mentions: ['agent:remy-extra', 'person:remy'] }),
        post({
          messageId: 'msg-2',
          revision: 6n,
          sender: 'agent:agent:remy',
          text: 'Different opaque',
          mentions: ['agent:remy2'],
        }),
      ],
    }),
  });
  expect(container).toBeEmptyDOMElement();
});

it('counts exact agent:focus authorship and mentions without showing bodies or other IDs', () => {
  const onOpen = vi.fn();
  renderFlow({
    focus: 'remy',
    channelId: 'releases',
    onOpen,
    snapshot: snapshot({
      posts: [
        post({
          messageId: 'msg-authored',
          sender: 'agent:remy',
          text: 'Secret authored body naming person:ada',
          mentions: ['person:ada', 'agent:quinn'],
        }),
        post({
          messageId: 'msg-mention',
          revision: 6n,
          sender: 'agent:quinn',
          text: 'Ping remy privately',
          mentions: ['agent:remy', 'person:ada'],
        }),
        post({
          messageId: 'msg-both',
          revision: 7n,
          sender: 'agent:remy',
          text: 'Self mention stays private',
          mentions: ['agent:remy'],
        }),
        post({
          messageId: 'msg-near',
          revision: 8n,
          sender: 'agent:remy-extra',
          text: 'Prefix lookalike',
          mentions: ['agent:remy2'],
        }),
      ],
    }),
  });

  const button = screen.getByRole('button', {
    name: 'Open channel releases, 2 posts, 2 mentions, on this page',
  });
  expect(button).toBeVisible();
  expect(button).toHaveTextContent('releases');
  expect(button).toHaveTextContent('2 posts');
  expect(button).toHaveTextContent('2 mentions');
  expect(button).toHaveTextContent('on this page');
  expect(screen.queryByText(/Secret/)).toBeNull();
  expect(screen.queryByText(/Ping remy/)).toBeNull();
  expect(screen.queryByText(/person:ada/)).toBeNull();
  expect(screen.queryByText(/agent:quinn/)).toBeNull();
  expect(screen.queryByText(/agent:remy/)).toBeNull();
  expect(screen.queryByText(/msg-/)).toBeNull();

  fireEvent.click(button);
  expect(onOpen).toHaveBeenCalledExactlyOnceWith();
});

it('prefixes opaque IDs that already start with agent: exactly as Rust does', () => {
  renderFlow({
    focus: 'agent:remy',
    snapshot: snapshot({
      posts: [
        post({
          sender: 'agent:agent:remy',
          text: 'Double-prefixed author',
          mentions: ['agent:remy'],
        }),
        post({
          messageId: 'msg-2',
          revision: 6n,
          sender: 'agent:quinn',
          text: 'Mentions the double-prefixed principal',
          mentions: ['agent:agent:remy'],
        }),
      ],
    }),
  });

  expect(
    screen.getByRole('button', {
      name: 'Open channel releases, 1 post, 1 mention, on this page',
    }),
  ).toBeVisible();
  expect(screen.queryByText(/agent:agent:remy/)).toBeNull();
  expect(screen.queryByText(/agent:remy/)).toBeNull();
  expect(screen.queryByText(/Double-prefixed/)).toBeNull();
});

it('disappears when joined access is lost even if matching posts remain', () => {
  const view = renderFlow({
    snapshot: snapshot({
      posts: [post({ sender: 'agent:remy', text: 'Still present', mentions: ['agent:remy'] })],
    }),
  });
  expect(screen.getByRole('button', { name: /Open channel releases/ })).toBeVisible();

  view.rerender(
    <MemberChannelFlow
      focus="remy"
      channelId="releases"
      snapshot={snapshot({
        joined: false,
        cursor: 0n,
        posts: [post({ sender: 'agent:remy', text: 'Still present', mentions: ['agent:remy'] })],
      })}
      onOpen={vi.fn()}
    />,
  );
  expect(view.container).toBeEmptyDOMElement();
});
