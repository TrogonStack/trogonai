import { screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';

import { renderApp } from '@/test/render-app';

describe('Agent teams design preview', () => {
  it('keeps direct requests out of the channel and other agents’ inboxes', async () => {
    const user = userEvent.setup();
    renderApp('/teams');
    await screen.findByText('Design preview');
    expect(screen.getByRole('link', { name: 'Agent teams' })).toHaveAttribute('href', '/teams');
    const messages = within(screen.getByRole('list', { name: 'Messages' }));
    expect(messages.getByText(/r17 reuses the payment key/)).toBeVisible();
    expect(messages.queryByText(/Please fix duplicate/)).toBeNull();
    await user.click(screen.getByRole('button', { name: 'Private' }));
    expect(messages.getByText(/I picked up the retry test/)).toBeVisible();
    expect(messages.queryByText(/Please fix duplicate/)).toBeNull();
    await user.click(screen.getByRole('button', { name: /Remy Engineer/ }));
    expect(messages.getByText(/Please fix duplicate/)).toBeVisible();
    expect(messages.queryByText(/I picked up the retry test/)).toBeNull();
    await user.click(screen.getByRole('button', { name: /Ada Reviewer/ }));
    expect(screen.getByText('No private messages for Ada.')).toBeVisible();
    await user.click(screen.getByRole('button', { name: '#checkout' }));
    expect(messages.getByText(/r17 reuses the payment key/)).toBeVisible();
  });
  it('shows claim expiry and reassignment while retaining exactly one accepted result on late return', async () => {
    const user = userEvent.setup();
    renderApp('/teams');
    await user.click(await screen.findByRole('button', { name: 'Simulate timeout' }));
    expect(screen.getByRole('button', { name: 'Kit Tester Offline' })).toBeVisible();
    await user.click(screen.getByRole('button', { name: 'Claim as Sol' }));
    expect(screen.getByRole('button', { name: 'Sol Tester Testing' })).toHaveAttribute('aria-pressed', 'true');
    await user.click(screen.getByRole('button', { name: 'Finish verification' }));
    expect(screen.getByText('Sol’s result accepted')).toBeVisible();
    await user.click(screen.getByRole('button', { name: 'Send late result' }));
    expect(screen.getByText('Kit’s result rejected')).toBeVisible();
    expect(screen.getAllByText(/result accepted/)).toHaveLength(1);
    expect(screen.getAllByText(/Verified r17. Two attempts/)).toHaveLength(1);
    await user.click(screen.getByRole('button', { name: 'Replay scenario' }));
    expect(screen.getByText('Kit is testing r17')).toBeVisible();
    expect(screen.queryByText(/result accepted/)).toBeNull();
  });
});
