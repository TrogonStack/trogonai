import { create } from '@bufbuild/protobuf';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { act, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { board } from '@trogonai/proto';
import { StrictMode } from 'react';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';

import type { BoardClient } from '../client';
import { BoardClientProvider } from '../context';
import { BoardRestProvider, createBoardRest, type BoardRest } from '../rest';
import { TerminalPanel } from './terminal-panel';
import { fakeRest, json, verifiedRun } from './test-support';

const run = { epoch: '3', session: 'sess-1', terminal: 'sandbox-terminal:lease-1:term-1' };
const dead = { verified: false, reason: 'unavailable' };
const unavailable = "The task's agent process does not answer. The terminal is unavailable.";
const livePath = '/board/v1alpha1/boards/b/threads/t-1/live-run';

let opened: string[];

beforeEach(() => {
  opened = [];
  vi.stubGlobal(
    'WebSocket',
    class {
      static OPEN = 1;
      constructor(url: string) {
        opened.push(url);
      }
      close() {}
    },
  );
  vi.stubGlobal('fetch', vi.fn(serveStatus));
});

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

async function serveStatus() {
  return json({ state: 'ready', credentials: 'session', terminal: true });
}

function renderPanel(rest: BoardRest) {
  const thread = create(board.ThreadSchema, {
    threadId: 't-1',
    task: {
      state: 'claimed',
      session: run.session,
      lease: { epoch: 3n, expiresAtMs: BigInt(Date.now() + 600_000) },
      liveRun: { liveness: 'running', terminal: run.terminal },
    },
  });
  render(
    <StrictMode>
      <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
        <BoardClientProvider client={{ getThread: async () => thread } as unknown as BoardClient} sessionTag="tag_1">
          <BoardRestProvider rest={rest}>
            <TerminalPanel boardId="b" thread={thread} />
          </BoardRestProvider>
        </BoardClientProvider>
      </QueryClientProvider>
    </StrictMode>,
  );
}

const offers = () => screen.queryAllByRole('button').map((button) => button.textContent);

it('opens the socket naming the session this tab shows', async () => {
  renderPanel(fakeRest(() => json(verifiedRun(run))));
  await userEvent.click(await screen.findByRole('button', { name: 'View terminal' }));
  await waitFor(() => expect(opened).toHaveLength(1));
  const url = new URL(opened[0]);
  expect(url.pathname + url.search).toBe('/v1/ws?session=tag_1');
});

it('offers the terminal only once Board says the worker is alive', async () => {
  let answer!: (response: Response) => void;
  const rest = fakeRest(() => new Promise<Response>((resolve) => (answer = resolve)));
  renderPanel(rest);
  expect(await screen.findByText("Checking whether the task's agent process answers…")).toBeVisible();
  expect(rest).toHaveBeenLastCalledWith(livePath, { signal: expect.any(AbortSignal) });
  expect(offers()).toEqual([]);
  await act(async () => answer(json(verifiedRun(run))));
  expect(offers()).toEqual(['View terminal', 'Resume with input']);
});

it('says when the worker does not answer, and offers the terminal once it does', async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  let answer: object = dead;
  renderPanel(fakeRest(() => json(answer)));
  expect(await screen.findByText(unavailable)).toBeVisible();
  expect(offers()).toEqual([]);
  answer = verifiedRun(run);
  await act(() => vi.advanceTimersByTimeAsync(15_000));
  expect(screen.queryByText(unavailable)).toBeNull();
  expect(offers()).toEqual(['View terminal', 'Resume with input']);
});

it('withdraws the offer without opening a socket when the worker died since it was made', async () => {
  let answer: object = verifiedRun(run);
  renderPanel(fakeRest(() => json(answer)));
  const view = await screen.findByRole('button', { name: 'View terminal' });
  answer = dead;
  await userEvent.click(view);
  expect(await screen.findByText(unavailable)).toBeVisible();
  expect(offers()).toEqual([]);
  expect(opened).toEqual([]);
});

it('names the session on the check, and offers no terminal once another session replaced it', async () => {
  const onCredentialRefused = vi.fn();
  const fetch = vi.fn(async (url: RequestInfo | URL, _init?: RequestInit) =>
    url === '/board/status'
      ? serveStatus()
      : new Response('{}', { status: 409, headers: { 'TrogonAI-Session': 'mismatch' } }),
  );
  vi.stubGlobal('fetch', fetch);
  renderPanel(createBoardRest({ sessionTag: 'tag_1', onCredentialRefused }));
  expect(await screen.findByText(unavailable)).toBeVisible();
  expect(onCredentialRefused).toHaveBeenCalled();
  expect(offers()).toEqual([]);
  const check = fetch.mock.calls.find(([url]) => url === livePath)!;
  expect(new Headers(check[1]?.headers).get('TrogonAI-Session')).toBe('tag_1');
});
