import { act, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';

import GatewayDashboard from './gateway-dashboard';

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

it('checks the configured listener through the signed-in Console and refreshes after startup', async () => {
  const fetch = vi
    .fn()
    .mockResolvedValueOnce(Response.json({ port: 8500, status: 'unreachable' }))
    .mockResolvedValueOnce(Response.json({ port: 8500, status: 'reachable' }));
  vi.stubGlobal('fetch', fetch);
  render(<GatewayDashboard />);
  expect(await screen.findByText('Listener unreachable')).toBeVisible();
  expect(screen.getByText('http://127.0.0.1:8500')).toBeVisible();
  expect(screen.getByText(/trogonai-llm-gateway serve/)).toBeVisible();
  expect(fetch).toHaveBeenCalledExactlyOnceWith(
    '/__console/llm-gateway',
    expect.objectContaining({
      cache: 'no-store',
      credentials: 'same-origin',
      mode: 'same-origin',
      redirect: 'error',
    }),
  );
  fireEvent.click(screen.getByRole('button', { name: 'Refresh' }));
  expect(await screen.findByText('Listener reachable')).toBeVisible();
  expect(screen.queryByText(/trogonai-llm-gateway serve/)).not.toBeInTheDocument();
  expect(screen.getByText(/Provider access requires an authenticated request/)).toBeVisible();
  expect(screen.getByText('/v1/messages/count_tokens')).toBeVisible();
});

it('distinguishes an unexpected reply from a missing listener', async () => {
  vi.stubGlobal('fetch', vi.fn().mockResolvedValue(Response.json({ port: 8319, status: 'unexpected' })));
  render(<GatewayDashboard />);
  expect(await screen.findByText('Unexpected response')).toBeVisible();
  expect(screen.queryByText('Listener reachable')).not.toBeInTheDocument();
});

it('removes stale success when an automatic refresh fails and stops polling on unmount', async () => {
  vi.useFakeTimers();
  const fetch = vi
    .fn()
    .mockResolvedValueOnce(Response.json({ port: 8319, status: 'reachable' }))
    .mockRejectedValue(new Error('Offline'));
  vi.stubGlobal('fetch', fetch);
  const view = render(<GatewayDashboard />);
  await act(() => vi.advanceTimersByTimeAsync(100));
  expect(screen.getByText('Listener reachable')).toBeVisible();
  await act(() => vi.advanceTimersByTimeAsync(10_000));
  expect(screen.getByText('Status unavailable')).toBeVisible();
  expect(screen.queryByText('Listener reachable')).not.toBeInTheDocument();
  view.unmount();
  await act(() => vi.advanceTimersByTimeAsync(20_000));
  expect(fetch).toHaveBeenCalledTimes(2);
});

it('does not show a successful check for malformed Console data', async () => {
  vi.stubGlobal('fetch', vi.fn().mockResolvedValue(Response.json({ port: 65536, status: 'reachable' })));
  render(<GatewayDashboard />);
  expect(await screen.findByText('Status unavailable')).toBeVisible();
  expect(screen.queryByText(/127.0.0.1/)).not.toBeInTheDocument();
});
