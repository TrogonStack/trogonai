import { act, fireEvent, render, screen, within } from '@testing-library/react';
import { expect, it, vi } from 'vitest';

import type { AgentPresence, HandoffEntry } from './activity-client';
import { AuthorizedTopology, authorizedRelationships, MAX_VISIBLE_TOPOLOGY_MEMBERS } from './authorized-topology';
import { MAX_VISIBLE_HANDOFF_PATHS } from './handoff-paths';

function entry(overrides: Partial<HandoffEntry> = {}): HandoffEntry {
  return {
    handoffId: 'handoff-1',
    senderAgentId: 'agent:quinn',
    recipientAgentId: 'agent:remy',
    status: 'queued',
    replyTo: '',
    revision: 1n,
    timestampMs: 1_700_000_000_000n,
    ...overrides,
  };
}

function presence(overrides: Partial<AgentPresence> = {}): AgentPresence {
  return {
    agentId: 'agent:remy',
    agentRevision: 2n,
    availability: 'ready',
    condition: '',
    deliveryCapability: 'on_user_prompt',
    expiresAtMs: 4_102_444_800_000n,
    ...overrides,
  };
}

it('keeps only directed pairs among current members and drops removed Agents', () => {
  expect(
    authorizedRelationships(
      ['agent:quinn', 'agent:remy'],
      [
        entry({
          handoffId: 'keep',
          senderAgentId: 'agent:quinn',
          recipientAgentId: 'agent:remy',
          timestampMs: 1_700_000_000_100n,
        }),
        entry({
          handoffId: 'removed-recipient',
          senderAgentId: 'agent:quinn',
          recipientAgentId: 'agent:sage',
          timestampMs: 1_700_000_000_200n,
        }),
        entry({
          handoffId: 'removed-sender',
          senderAgentId: 'agent:sage',
          recipientAgentId: 'agent:remy',
          timestampMs: 1_700_000_000_300n,
        }),
        entry({
          handoffId: 'self',
          senderAgentId: 'agent:quinn',
          recipientAgentId: 'agent:quinn',
          timestampMs: 1_700_000_000_400n,
        }),
      ],
    ).map((path) => [path.senderAgentId, path.recipientAgentId, path.handoffId]),
  ).toEqual([['agent:quinn', 'agent:remy', 'keep']]);
});

it('never invents mesh pairs from membership alone', () => {
  expect(authorizedRelationships(['agent:quinn', 'agent:remy', 'agent:sage'], [])).toEqual([]);
});

it('renders current members with presence and live relationships without private payloads', () => {
  const onSelect = vi.fn();
  render(
    <AuthorizedTopology
      memberIds={['agent:remy', 'agent:quinn', 'agent:ghost']}
      agents={[
        presence({ agentId: 'agent:quinn', availability: 'busy' }),
        presence({ agentId: 'agent:remy', availability: 'ready' }),
        presence({
          agentId: 'agent:outsider',
          availability: 'ready',
          privateRoleId: 'role:sample-author',
          privateMaxBudget: 3n,
          deliveryCapability: 'private_role_worker',
        }),
      ]}
      entries={[
        entry({
          handoffId: 'h-forward',
          senderAgentId: 'agent:quinn',
          recipientAgentId: 'agent:remy',
          status: 'accepted',
          replyTo: 'msg-private-9',
          timestampMs: 1_700_000_000_100n,
        }),
        entry({
          handoffId: 'h-removed',
          senderAgentId: 'agent:quinn',
          recipientAgentId: 'agent:outsider',
          status: 'queued',
          timestampMs: 1_700_000_000_200n,
        }),
      ]}
      onSelect={onSelect}
    />,
  );

  const region = screen.getByRole('region', { name: 'Team exchanges' });
  expect(within(region).getByText('Team exchanges')).toBeVisible();
  expect(within(region).queryByText('Authorized routes')).toBeNull();
  expect(within(region).getByText('Observed paths')).toBeVisible();
  expect(screen.queryByText(/msg-private-9/)).toBeNull();
  expect(screen.queryByText(/h-forward/)).toBeNull();
  expect(screen.queryByText(/role:sample-author/)).toBeNull();
  expect(screen.queryByText('agent:outsider')).toBeNull();

  const roster = within(region).getByRole('list', { name: 'Current members' });
  expect(within(roster).getByLabelText('agent:ghost, not observed')).toBeVisible();
  expect(within(roster).getByLabelText('agent:quinn, Busy')).toBeVisible();
  expect(within(roster).getByLabelText('agent:remy, Ready')).toBeVisible();
  expect(within(roster).getAllByRole('listitem')).toHaveLength(3);

  const relationships = within(region).getByRole('region', { name: 'Handoff paths' });
  const path = within(relationships).getByRole('button', {
    name: /agent:quinn to agent:remy, 1 exchange, latest accepted/,
  });
  expect(path).toBeVisible();
  expect(within(relationships).queryByText(/agent:outsider/)).toBeNull();
  fireEvent.click(path);
  expect(onSelect).toHaveBeenCalledExactlyOnceWith('h-forward');
});

it('explains an empty roster without inventing sample identities', () => {
  render(<AuthorizedTopology memberIds={['', '  ']} agents={[presence()]} entries={[entry()]} onSelect={vi.fn()} />);
  expect(screen.getByRole('status')).toHaveTextContent('No current Team members.');
  expect(screen.queryByText(/agent:example/)).toBeNull();
  expect(screen.queryByText(/sample/i)).toBeNull();
  expect(screen.queryByRole('list', { name: 'Current members' })).toBeNull();
  expect(screen.queryByRole('region', { name: 'Handoff paths' })).toBeNull();
});

it('bounds dense membership and relationship rows deterministically', () => {
  const members = Array.from({ length: MAX_VISIBLE_TOPOLOGY_MEMBERS + 4 }, (_, index) => `agent:m${index}`);
  const entries = Array.from({ length: MAX_VISIBLE_HANDOFF_PATHS + 3 }, (_, index) =>
    entry({
      handoffId: `handoff-${index}`,
      senderAgentId: `agent:sender-${String(index).padStart(2, '0')}`,
      recipientAgentId: 'agent:hub',
      status: index % 2 === 0 ? 'queued' : 'accepted',
      revision: BigInt(index + 1),
      timestampMs: 1_700_000_000_000n + BigInt(index),
    }),
  );
  const rosterMembers = [...members, 'agent:hub', ...entries.map((item) => item.senderAgentId)];

  render(<AuthorizedTopology memberIds={rosterMembers} agents={[]} entries={entries} onSelect={vi.fn()} />);

  const roster = within(screen.getByRole('list', { name: 'Current members' })).getAllByRole('listitem');
  expect(roster).toHaveLength(MAX_VISIBLE_TOPOLOGY_MEMBERS);
  fireEvent.click(screen.getByRole('button', { name: /Show all/ }));
  expect(within(screen.getByRole('list', { name: 'Current members' })).getAllByRole('listitem')).toHaveLength(
    rosterMembers.length,
  );

  const buttons = within(screen.getByRole('region', { name: 'Handoff paths' })).getAllByRole('button');
  expect(buttons).toHaveLength(MAX_VISIBLE_HANDOFF_PATHS);
  expect(buttons[0]).toHaveAccessibleName(/agent:sender-10 to agent:hub/);
  expect(screen.queryByRole('button', { name: /agent:sender-02 to agent:hub/ })).toBeNull();
  expect(screen.getByRole('note')).toHaveTextContent(
    `Showing the ${MAX_VISIBLE_HANDOFF_PATHS} most recent paths out of ${entries.length}.`,
  );
});

it('clears pressed selection when the selected exchange leaves the authorized set', () => {
  const onSelect = vi.fn();
  const first = [
    entry({
      handoffId: 'keep-me',
      senderAgentId: 'agent:ada',
      recipientAgentId: 'agent:sol',
      status: 'queued',
    }),
  ];
  const { rerender } = render(
    <AuthorizedTopology
      memberIds={['agent:ada', 'agent:sol']}
      agents={[]}
      entries={first}
      selectedId="keep-me"
      onSelect={onSelect}
    />,
  );
  const path = screen.getByRole('button', { name: /agent:ada to agent:sol/ });
  expect(path).toHaveAttribute('aria-pressed', 'true');

  rerender(
    <AuthorizedTopology
      memberIds={['agent:ada']}
      agents={[]}
      entries={first}
      selectedId="keep-me"
      onSelect={onSelect}
    />,
  );
  expect(screen.queryByRole('button', { name: /agent:ada to agent:sol/ })).toBeNull();
  expect(screen.getByRole('status')).toHaveTextContent(/No handoff exchanges among current members/);
});

it('expires one Session independently while a second Session remains busy', async () => {
  vi.useFakeTimers();
  try {
    const now = BigInt(Date.now());
    render(
      <AuthorizedTopology
        memberIds={['agent:remy']}
        entries={[]}
        onSelect={vi.fn()}
        agents={[presence({ expiresAtMs: now + 20n }), presence({ availability: 'busy', expiresAtMs: now + 5000n })]}
      />,
    );
    expect(screen.getByLabelText('agent:remy, Ready, Busy')).toBeVisible();
    await act(() => vi.advanceTimersByTimeAsync(20));
    expect(screen.getByLabelText('agent:remy, Offline, Busy')).toBeVisible();
  } finally {
    vi.useRealTimers();
  }
});

it('filters both directions for a member and restores all paths when deselected', () => {
  render(
    <AuthorizedTopology
      memberIds={['agent:remy', 'agent:quinn', 'agent:sage']}
      agents={[]}
      entries={[
        entry(),
        entry({ senderAgentId: 'agent:remy', recipientAgentId: 'agent:quinn', handoffId: 'return' }),
        entry({ recipientAgentId: 'agent:sage', handoffId: 'third' }),
      ]}
      onSelect={vi.fn()}
    />,
  );
  const paths = within(screen.getByRole('region', { name: 'Handoff paths' }));
  const remy = screen.getByRole('button', { name: 'agent:remy, not observed' });
  fireEvent.click(remy);
  expect(paths.getAllByRole('button')).toHaveLength(2);
  expect(paths.queryByText('agent:sage')).toBeNull();
  fireEvent.click(remy);
  expect(paths.getAllByRole('button')).toHaveLength(3);
});
