import { Buffer } from 'node:buffer';
import { request } from 'node:http';

import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { fireEvent, render, screen } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { activityClient } from '../activity-client';
import { SessionInputPanel } from '../session-input-panel';

const TEAM = 'checkout';
const ORIGIN = 'https://console.example';
const TAG = 'live';

const allowedRoutes = new Set([
  '/trogonai.teams.v1alpha1.TeamCollaborationService/GetActivity',
  '/trogonai.teams.v1alpha1.TeamInputService/GetSessionInput',
  '/trogonai.teams.v1alpha1.TeamInputService/AnswerSessionInput',
]);

function required(name: 'TROGONAI_TEAM_REVIEW_SOCKET' | 'TROGONAI_TEAM_REVIEW_PROJECT') {
  const value = process.env[name]?.trim();
  if (!value) throw new Error(`Missing ${name}`);
  return value;
}

function bridge(socketPath: string): typeof fetch {
  return async (input, init) => {
    const url = new URL(typeof input === 'string' || input instanceof URL ? input : input.url);
    if (url.origin !== ORIGIN || !allowedRoutes.has(url.pathname)) throw new Error('Unsupported review route');
    if ((init?.method ?? 'GET').toUpperCase() !== 'POST') throw new Error('Unsupported review method');

    const payload = new Uint8Array(await new Response(init?.body).arrayBuffer());
    return new Promise<Response>((resolve, reject) => {
      const upstream = request(
        {
          socketPath,
          path: url.pathname,
          method: 'POST',
          agent: false,
          headers: { 'content-type': 'application/proto', 'content-length': payload.byteLength },
          signal: init?.signal ?? undefined,
        },
        (reply) => {
          const chunks: Buffer[] = [];
          reply.on('data', (chunk: Buffer) => chunks.push(chunk));
          reply.once('error', reject);
          reply.once('end', () => {
            resolve(
              new Response(new Uint8Array(Buffer.concat(chunks)), {
                status: reply.statusCode,
                headers: { 'content-type': reply.headers['content-type'] ?? '' },
              }),
            );
          });
        },
      );
      upstream.once('error', reject);
      upstream.end(payload);
    });
  };
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe('signed registry review choice', () => {
  it('finds the pending review and confirms Security after losing the answer response', async () => {
    const socketPath = required('TROGONAI_TEAM_REVIEW_SOCKET');
    const project = required('TROGONAI_TEAM_REVIEW_PROJECT');
    expect(window.location.origin).toBe(ORIGIN);
    const send = bridge(socketPath);
    let lostReplies = 0;
    vi.stubGlobal('fetch', async (input: RequestInfo | URL, init?: RequestInit) => {
      const response = await send(input, init);
      if (response.ok && String(input).endsWith('/AnswerSessionInput')) {
        // The signed host already accepted the decision. Lose only the response.
        await response.body?.cancel();
        lostReplies++;
        throw new TypeError('Connection closed after submission');
      }
      return response;
    });

    const { entries } = await activityClient(TAG).getActivity(project, TEAM, AbortSignal.timeout(10_000));
    expect(entries).toHaveLength(1);

    const panel = render(
      <QueryClientProvider client={new QueryClient()}>
        <SessionInputPanel
          project={project}
          teamId={TEAM}
          tag={TAG}
          entries={entries}
          onUnauthenticated={() => {
            throw new Error('Signed review session expired');
          }}
        />
      </QueryClientProvider>,
    );
    try {
      fireEvent.click(screen.getByRole('button', { name: 'Find pending reviews' }));
      fireEvent.click(await screen.findByRole('button', { name: 'Open review for ' + entries[0].handoffId }));
      expect(await screen.findByRole('button', { name: 'Security' })).toBeEnabled();
      fireEvent.click(screen.getByRole('button', { name: 'Security' }));
      expect(await screen.findByText('Answered with Security.')).toBeVisible();
      expect(lostReplies).toBe(1);
      expect(screen.queryByRole('button', { name: 'Security' })).toBeNull();
    } finally {
      panel.unmount();
    }
  });
});
