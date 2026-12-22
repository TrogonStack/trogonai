import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { render, screen } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { BoardGate } from './gate';

function serve(status: unknown) {
  vi.stubGlobal(
    'fetch',
    vi.fn(async () => new Response(JSON.stringify(status), { headers: { 'Content-Type': 'application/json' } })),
  );
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={queryClient}>
      <BoardGate>
        <p>board content</p>
      </BoardGate>
    </QueryClientProvider>,
  );
}

afterEach(() => vi.unstubAllGlobals());

describe('BoardGate', () => {
  it('reports an unconfigured upstream', async () => {
    serve({ state: 'not-configured', credentials: 'none' });
    expect(await screen.findByRole('alert')).toHaveTextContent('Board is not configured for this Console');
    expect(screen.queryByText('board content')).not.toBeInTheDocument();
  });

  it('reports a missing credential', async () => {
    serve({ state: 'credential-unavailable', credentials: 'none' });
    expect(await screen.findByRole('alert')).toHaveTextContent('no Board credential');
  });

  it('renders the area when the server holds the credential', async () => {
    serve({ state: 'ready', credentials: 'server' });
    expect(await screen.findByText('board content')).toBeInTheDocument();
  });
});
