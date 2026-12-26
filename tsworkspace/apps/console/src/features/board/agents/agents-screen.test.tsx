import { create, type MessageInitShape } from '@bufbuild/protobuf';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { RouterProvider, createMemoryHistory, createRootRoute, createRouter } from '@tanstack/react-router';
import { act, fireEvent, render, screen, within } from '@testing-library/react';
import { board } from '@trogonai/proto';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import type { BoardClient } from '../client';
import { BoardClientProvider } from '../context';
import { AgentsScreen } from './agents-screen';

type Init<T> = Omit<T, '$typeName'>;
type EntryInit = Init<MessageInitShape<typeof board.TaskListEntrySchema>>;
type AgentsInit = Init<MessageInitShape<typeof board.BoardAgentsSchema>>;

// The viewer's clock runs three hours behind the server's.
const LOCAL = new Date(2026, 0, 5, 12, 0, 0).getTime();
const SERVER = LOCAL + 3 * 3_600_000;
const POLL = 15_000;
const WINDOW = 3000;

const ago = (seconds: number) => BigInt(SERVER - seconds * 1000);
const midnight = (day: number) => BigInt(new Date(2026, 0, day).getTime());

function entry(threadId: string, markdown: string, init: EntryInit = {}) {
  return create(board.TaskListEntrySchema, {
    threadId,
    channel: 'builds',
    root: { id: threadId, content: { markdown } },
    task: { state: 'claimed' },
    stateChangedAtMs: ago(60),
    worker: { id: 'agent-1', name: 'Scout' },
    ...init,
  });
}

function agents(init: AgentsInit = {}) {
  return create(board.BoardAgentsSchema, {
    boardId: 'brd-1',
    asOfMs: BigInt(SERVER),
    available: [
      { actor: { id: 'agent-2', name: 'Metrics Planner' }, channel: 'builds', seenAtMs: ago(4) },
      {
        actor: { id: 'agent-2', name: 'Metrics Planner' },
        channel: 'docs',
        labels: { gpu: 'a100' },
        seenAtMs: ago(9),
      },
    ],
    working: {
      tasks: [
        entry('thr-1', '# Restart the **metrics** collector\n\nStop the old one first.\nThen start the new one.', {
          // Another agent claimed it first, so only the current claim counts.
          startedAtMs: ago(400),
          stateChangedAtMs: ago(74),
        }),
      ],
      total: 1n,
    },
    attention: {
      tasks: [
        entry('thr-2', 'Rotate keys', { task: { state: 'blocked', reason: 'Waiting for the vault owner' } }),
        entry('thr-3', 'Publish notes', { task: { state: 'failed', reason: 'Exit code 2' } }),
        entry('thr-4', 'Clean disks', {
          task: { state: 'claimed', permission: { requestId: 'r1', operation: 'rm -rf build' } },
        }),
      ],
      total: 3n,
    },
    done: { tasks: [entry('thr-5', 'Fix the state machine', { stateChangedAtMs: ago(400) })], total: 32n },
    queuedTotal: 7n,
    medianTurnaroundMs: 373_000n,
    ...init,
  });
}

const review = (total = 1n) =>
  create(board.RepositoryBoardSchema, {
    columns: [
      { status: board.IssueStatus.TODO, total: 0n },
      {
        status: board.IssueStatus.IN_REVIEW,
        total,
        issues: [
          {
            id: 'iss-9',
            number: 9n,
            title: 'Split the tail',
            channel: 'web',
            assignees: ['ana'],
            updatedAtMs: ago(120),
          },
        ],
      },
    ],
  });

// A tail the test feeds. It stays open between events, as Board's does.
function feed() {
  const queue: board.Event[] = [];
  let wake: (() => void) | undefined;
  return {
    push: (...kinds: string[]) => {
      queue.push(...kinds.map((kind) => create(board.EventSchema, { kind, threadId: 'thr-1' })));
      wake?.();
    },
    tail: vi.fn(async function* (_request: unknown, options?: { signal?: AbortSignal }) {
      while (!options?.signal?.aborted) {
        while (queue.length > 0) yield queue.shift()!;
        await new Promise<void>((resolve) => (wake = resolve));
      }
    }),
  };
}

function setup(methods: { getBoardAgents?: unknown; getRepositoryBoard?: unknown } = {}) {
  const live = feed();
  const getBoardAgents = vi.fn((methods.getBoardAgents ?? (async () => agents())) as (...args: any[]) => Promise<any>);
  const getRepositoryBoard = vi.fn(
    (methods.getRepositoryBoard ?? (async () => review())) as (...args: any[]) => Promise<any>,
  );
  const client = { getBoardAgents, getRepositoryBoard, tail: live.tail } as unknown as BoardClient;
  const router = createRouter({
    routeTree: createRootRoute({ component: () => <AgentsScreen boardId="brd-1" /> }),
    history: createMemoryHistory({ initialEntries: ['/'] }),
  });
  const view = render(
    <QueryClientProvider client={new QueryClient()}>
      <BoardClientProvider client={client}>
        <RouterProvider router={router as never} />
      </BoardClientProvider>
    </QueryClientProvider>,
  );
  return { ...view, ...live, getBoardAgents, getRepositoryBoard };
}

const advance = (ms: number) => act(() => vi.advanceTimersByTimeAsync(ms));
const column = (name: string) => within(screen.getByRole('region', { name }));
const stat = (label: string) => screen.getByText(label, { selector: 'dt' }).parentElement!;
const loaded = () => screen.findByRole('link', { name: 'Restart the metrics collector' });

beforeEach(() => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  vi.setSystemTime(LOCAL);
});
afterEach(() => {
  vi.restoreAllMocks();
  vi.useRealTimers();
});

describe('AgentsScreen', () => {
  it('shows every column with its count and the summary', async () => {
    const { getBoardAgents, getRepositoryBoard } = setup();
    await loaded();
    for (const [name, total] of [
      ['Ready', 1],
      ['In progress', 1],
      ['Needs attention', 3],
      ['In review', 1],
      ['Done today', 32],
    ] as const) {
      expect(column(name).getByText('Total:', { exact: false }).parentElement).toHaveTextContent(`Total: ${total}`);
      expect(column(name).getByRole('list', { name })).toBeInTheDocument();
    }
    expect(stat('Done today')).toHaveTextContent('32');
    expect(stat('Median turnaround')).toHaveTextContent('6m 13s');
    expect(stat('Working')).toHaveTextContent('1');
    expect(stat('Needs attention')).toHaveTextContent('3');
    expect(stat('Queued')).toHaveTextContent('7');
    expect(getBoardAgents.mock.calls[0]![0]).toEqual({ boardId: 'brd-1', doneSinceMs: midnight(5), limit: 50 });
    expect(getRepositoryBoard.mock.calls[0]![0]).toMatchObject({
      boardId: 'brd-1',
      filter: { statuses: [board.IssueStatus.IN_REVIEW] },
    });
  });

  it('shows the title, excerpt, worker and channel of a task', async () => {
    setup();
    await loaded();
    const working = column('In progress');
    expect(working.getByText('Stop the old one first. Then start the new one.')).toBeInTheDocument();
    expect(working.getByText('Scout')).toBeInTheDocument();
    expect(working.getByText('S')).toHaveAttribute('aria-hidden', 'true');
    expect(working.getByText('builds')).toBeInTheDocument();
  });

  it('lists an agent once with every channel it asked in, also while it works', async () => {
    setup({
      getBoardAgents: async () =>
        agents({
          working: {
            tasks: [entry('thr-1', 'Busy', { worker: { id: 'agent-2', name: 'Metrics Planner' } })],
            total: 1n,
          },
        }),
    });
    await screen.findByRole('link', { name: 'Busy' });
    const ready = column('Ready');
    expect(ready.getAllByRole('listitem')).toHaveLength(1);
    expect(ready.getByText('builds, docs · gpu=a100')).toBeInTheDocument();
    expect(ready.getByText(/Asked for work/)).toHaveTextContent('Asked for work 4s ago');
    expect(ready.getByText('Also working on a task')).toBeInTheDocument();
    expect(column('In progress').getByText('Metrics Planner')).toBeInTheDocument();
  });

  it('says how many tasks and issues a cut list leaves out', async () => {
    setup({ getRepositoryBoard: async () => review(4n) });
    await loaded();
    expect(column('Done today').getByText('31 more not shown')).toBeInTheDocument();
    expect(column('In review').getByText('3 more not shown')).toBeInTheDocument();
    expect(column('In progress').queryByText(/not shown/)).toBeNull();
  });

  it('says there is no median instead of showing zero', async () => {
    setup({ getBoardAgents: async () => agents({ medianTurnaroundMs: undefined }) });
    await loaded();
    expect(stat('Median turnaround')).toHaveTextContent('No median yet');
  });

  it('says why each task needs attention', async () => {
    setup();
    await loaded();
    const [blocked, failed, permission] = column('Needs attention').getAllByRole('listitem');
    expect(blocked).toHaveTextContent('Blocked 1m agoWaiting for the vault owner');
    expect(failed).toHaveTextContent('Failed 1m agoExit code 2');
    expect(permission).toHaveTextContent('Asks permission rm -rf build');
    expect(permission).toHaveTextContent('Claimed 1m ago');
  });

  it('counts elapsed time from the server clock while the local clock is hours off', async () => {
    setup();
    await loaded();
    expect(column('In progress').getByText(/Working for/)).toHaveTextContent('Working for 1m 14s');
    expect(column('Done today').getByText(/^Done/, { selector: 'span' })).toHaveTextContent('Done 6m ago');
    await advance(5000);
    expect(column('In progress').getByText(/Working for/)).toHaveTextContent(/Working for 1m (19|20)s/);
  });

  it('asks again from the new midnight when the day changes', async () => {
    vi.setSystemTime(new Date(2026, 0, 5, 23, 59, 58));
    const { getBoardAgents } = setup();
    await loaded();
    expect(getBoardAgents).toHaveBeenCalledTimes(1);
    await advance(3000);
    expect(getBoardAgents).toHaveBeenCalledTimes(2);
    expect(getBoardAgents.mock.calls[1]![0].doneSinceMs).toBe(midnight(6));
  });

  it('reads once for a burst of events and never overlaps a slow read', async () => {
    let finish: (() => void) | undefined;
    let slow = false;
    const { push, tail, getBoardAgents, getRepositoryBoard } = setup({
      getBoardAgents: async () => {
        if (slow) await new Promise<void>((resolve) => (finish = resolve));
        return agents();
      },
    });
    await loaded();
    slow = true;
    push('task.created', 'task.ready', 'task.claimed', 'task.completed');
    await advance(500);
    push('task.claimed');
    expect(getBoardAgents).toHaveBeenCalledTimes(1);
    await advance(WINDOW);
    expect(getBoardAgents).toHaveBeenCalledTimes(2);
    push('task.failed', 'task.claimed');
    await advance(WINDOW * 2);
    expect(getBoardAgents).toHaveBeenCalledTimes(2);
    slow = false;
    await act(async () => finish!());
    await advance(WINDOW + 100);
    expect(getBoardAgents).toHaveBeenCalledTimes(3);
    expect(getRepositoryBoard).toHaveBeenCalledTimes(1);
    expect(tail).toHaveBeenCalledTimes(1);
  });

  it('ignores lease renewals and refreshes only the review column for an issue', async () => {
    const { push, tail, getBoardAgents, getRepositoryBoard } = setup();
    await loaded();
    const { filter } = tail.mock.calls[0]![0] as { filter: { kinds: string[] } };
    expect(filter.kinds).toContain('task.claimed');
    expect(filter.kinds).not.toContain('task.renewed');
    push('task.renewed', 'task.renewed', 'issue.updated');
    await advance(WINDOW + 100);
    expect(getBoardAgents).toHaveBeenCalledTimes(1);
    expect(getRepositoryBoard).toHaveBeenCalledTimes(2);
  });

  it('polls for presence only while the tab is visible', async () => {
    const { push, getBoardAgents } = setup();
    await loaded();
    await advance(POLL + 100);
    expect(getBoardAgents).toHaveBeenCalledTimes(2);
    const visibility = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('hidden');
    fireEvent(document, new Event('visibilitychange'));
    push('task.claimed');
    await advance(POLL * 2);
    expect(getBoardAgents).toHaveBeenCalledTimes(2);
    visibility.mockReturnValue('visible');
    fireEvent(document, new Event('visibilitychange', { bubbles: true }));
    await advance(100);
    expect(getBoardAgents).toHaveBeenCalledTimes(3);
  });

  it('keeps the agents when the issues fail', async () => {
    setup({ getRepositoryBoard: async () => Promise.reject(new Error('Issues are down')) });
    await loaded();
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not load issues in reviewIssues are down');
    expect(column('In review').getByText('Not available.')).toBeInTheDocument();
    expect(column('In review').queryByText('Total:', { exact: false })).toBeNull();
    expect(stat('Working')).toHaveTextContent('1');
  });

  it('keeps the issues when the agents fails, and holds the error through later polls', async () => {
    let answer: (() => void) | undefined;
    let polls = 0;
    setup({
      getBoardAgents: async () => {
        polls += 1;
        if (polls > 1) await new Promise<void>((resolve) => (answer = resolve));
        throw new Error('Agents are down');
      },
    });
    const issue = await screen.findByRole('link', { name: '#9 Split the tail' });
    expect(issue).toHaveAttribute('href', '/boards/brd-1/issues/iss-9');
    expect(column('In review').getByText('ana')).toBeInTheDocument();
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not load the agentsAgents are down');
    expect(stat('Working')).toHaveTextContent('Not available');
    await advance(POLL + 100);
    expect(answer).toBeDefined();
    expect(screen.getByRole('alert')).toHaveTextContent('Agents are down');
  });

  it('keeps showing the last answer and says it is stale when a refresh fails', async () => {
    const getBoardAgents = vi.fn().mockResolvedValueOnce(agents()).mockRejectedValue(new Error('Gateway timeout'));
    setup({ getBoardAgents });
    await loaded();
    expect(screen.queryByText(/Could not refresh/)).toBeNull();
    await advance(POLL + 100);
    expect(screen.getByText(/Could not refresh the agents/)).toHaveTextContent('Gateway timeout');
    expect(screen.getByRole('link', { name: 'Restart the metrics collector' })).toBeInTheDocument();
  });

  it('announces loading and then an empty board', async () => {
    let answer!: (value: board.BoardAgents) => void;
    setup({
      getBoardAgents: () => new Promise((resolve) => (answer = resolve)),
      getRepositoryBoard: async () => create(board.RepositoryBoardSchema, {}),
    });
    expect(await screen.findByText('Loading the agents...')).toHaveAttribute('role', 'status');
    await act(async () => answer(create(board.BoardAgentsSchema, { asOfMs: BigInt(SERVER) })));
    expect(await screen.findByText('No agent is asking for work.')).toBeInTheDocument();
    expect(screen.getByText('Nothing is being worked on.')).toBeInTheDocument();
    expect(screen.getByText('Nothing needs attention.')).toBeInTheDocument();
    expect(screen.getByText('No issue is in review.')).toBeInTheDocument();
    expect(screen.getByText('Nothing finished yet today.')).toBeInTheDocument();
  });

  it('shows initials or an icon, and never loads the avatar address of a profile', async () => {
    const worker = (id: string, name: string, workload = true) =>
      entry(`thr-${id}`, `Task ${id}`, { worker: { id, avatar: 'https://cdn.example/a.png', name, workload } });
    const { container } = setup({
      getBoardAgents: async () =>
        agents({
          available: [],
          attention: { tasks: [], total: 0n },
          done: { tasks: [], total: 0n },
          working: {
            tasks: [worker('a1', 'Site Checker'), worker('a2', '***'), worker('a3', '---', false)],
            total: 3n,
          },
        }),
    });
    const card = async (id: string) => (await screen.findByRole('link', { name: `Task ${id}` })).closest('li')!;
    expect(within(await card('a1')).getByText('SC')).toBeInTheDocument();
    expect((await card('a2')).querySelector('.lucide-bot')).toBeInTheDocument();
    expect((await card('a3')).querySelector('.lucide-user-round')).toBeInTheDocument();
    expect(container.querySelector('img')).toBeNull();
  });

  it('links each task to its thread in Channels', async () => {
    setup();
    expect(await loaded()).toHaveAttribute('href', '/boards/brd-1/channels?view=tasks&thread=thr-1');
    expect(screen.getByRole('link', { name: 'Fix the state machine' })).toHaveAttribute(
      'href',
      '/boards/brd-1/channels?view=tasks&thread=thr-5',
    );
  });
});
