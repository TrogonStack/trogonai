import { fireEvent, render, screen, within } from '@testing-library/react';
import { expect } from 'vitest';

import { ConsoleSession } from '@/components/console-session';

import type { ChannelRef } from '../channel-client';
import TeamRoster from '../team-roster';

type Viewer = { member: () => string; reply?: string } | { administrator: () => string; revoke: () => Promise<void> };

export async function readThroughPanel(viewer: Viewer, ref: ChannelRef, texts: string[]) {
  // Choose the cookie jar. The hosted page must discover its own session tag and capabilities.
  if ('member' in viewer) viewer.member();
  else viewer.administrator();
  const panel = render(
    <ConsoleSession hosted>
      <TeamRoster />
    </ConsoleSession>,
  );
  try {
    fireEvent.change(await screen.findByLabelText('Project ID'), { target: { value: ref.project } });
    fireEvent.change(screen.getByLabelText('Team ID'), { target: { value: ref.teamId } });
    fireEvent.click(screen.getByRole('button', { name: 'View roster' }));
    const activity =
      'member' in viewer ? 'You do not have access to this handoff activity.' : 'No handoff activity for this team.';
    expect(await screen.findByText(activity)).toBeVisible();
    fireEvent.click(await screen.findByRole('button', { name: ref.channelId }));
    const posts = await screen.findByRole('list', { name: 'Channel posts' });
    for (const text of texts) {
      expect(within(posts).getByText(text)).toBeVisible();
    }
    if ('member' in viewer) {
      if (!viewer.reply) return;
      fireEvent.click(within(posts).getByRole('button', { name: /^Reply to / }));
      fireEvent.change(screen.getByLabelText('Message'), { target: { value: viewer.reply } });
      fireEvent.click(screen.getByRole('button', { name: 'Send' }));
      expect(await within(posts).findByText(viewer.reply)).toBeVisible();
      return;
    }

    // Refresh the same mounted panel so a stale successful read cannot mask access loss.
    expect(screen.getByLabelText('Message')).toBeVisible();
    await viewer.revoke();
    fireEvent.click(screen.getByRole('button', { name: 'Refresh channel' }));
    expect(await screen.findByText('You do not have access to this channel.')).toBeVisible();
    expect(screen.queryByRole('list', { name: 'Channel posts' })).toBeNull();
    expect(screen.queryByRole('list', { name: 'Discovered channels' })).toBeNull();
    expect(screen.queryByLabelText('Message')).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'Refresh' }));
    expect(await screen.findByText('You do not have access to this team.')).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Refresh channel' })).toBeNull();
  } finally {
    panel.unmount();
  }
}
