import { create, type MessageInitShape } from '@bufbuild/protobuf';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { board } from '@trogonai/proto';
import { describe, expect, it, vi } from 'vitest';

import type { BoardClient } from '../client';
import { BoardClientProvider } from '../context';
import { formatDuration, formatTime, utcDayRange } from './format';
import { InsightsScreen } from './insights-screen';

const DONE = Date.UTC(2026, 0, 5, 12, 0, 0);

const insight = (overrides: MessageInitShape<typeof board.InsightIssueSchema>) =>
  create(board.InsightIssueSchema, {
    id: 'iss-1',
    number: 1n,
    title: 'Browser completion',
    completedAtMs: BigInt(DONE),
    ...overrides,
  });

const report = (overrides: MessageInitShape<typeof board.BoardInsightsSchema> = {}) =>
  create(board.BoardInsightsSchema, {
    throughput: 2n,
    medianCycleTimeMs: 5_400_000n,
    eligibleSampleSize: 1n,
    excludedCount: 1n,
    complete: true,
    lastProcessedEventAtMs: BigInt(DONE),
    issues: [
      insight({ startedAtMs: BigInt(DONE - 5_400_000), cycleTimeMs: 5_400_000n }),
      insight({ id: 'iss-2', number: 2n, title: 'No start', exclusionReason: 'missing_start' }),
    ],
    ...overrides,
  });

function setup(getBoardInsights: unknown) {
  const onOpenIssue = vi.fn();
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={queryClient}>
      <BoardClientProvider client={{ getBoardInsights } as unknown as BoardClient}>
        <InsightsScreen boardId="brd-1" onOpenIssue={onOpenIssue} />
      </BoardClientProvider>
    </QueryClientProvider>,
  );
  return onOpenIssue;
}

async function run(from = '2020-01-01', to = '2999-01-01') {
  const start = screen.getByLabelText('From (UTC, inclusive)');
  const end = screen.getByLabelText('To (UTC, exclusive)');
  await userEvent.clear(start);
  await userEvent.type(start, from);
  await userEvent.clear(end);
  await userEvent.type(end, to);
  await userEvent.click(screen.getByRole('button', { name: 'Run report' }));
}

describe('InsightsScreen', () => {
  it('loads the current UTC day by default', async () => {
    const getBoardInsights = vi.fn(async () => report());
    setup(getBoardInsights);
    expect(await screen.findByText('Complete history.')).toBeInTheDocument();
    const { start, end } = utcDayRange();
    expect((getBoardInsights.mock.calls as unknown as [[unknown]])[0][0]).toMatchObject({
      boardId: 'brd-1',
      startDate: start,
      endDate: end,
    });
  });

  it('shows the metrics, freshness and rows, and opens an issue', async () => {
    const onOpenIssue = setup(vi.fn(async () => report()));
    await screen.findByText('Complete history.');
    expect(document.getElementById('insights-throughput')).toHaveTextContent('2');
    expect(document.getElementById('insights-median')).toHaveTextContent('1 h 30 min');
    expect(document.getElementById('insights-sample')).toHaveTextContent('1');
    expect(screen.getByText(`Last processed event: ${formatTime(DONE)}`)).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Missing start (1)' })).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Open issue #1: Browser completion' }));
    expect(onOpenIssue).toHaveBeenCalledWith('iss-1');
  });

  it('narrows the table by the selected metric and exclusion reason', async () => {
    setup(vi.fn(async () => report()));
    await screen.findByText('Complete history.');
    const table = () => screen.getByRole('table', { name: 'Issues' });
    expect(within(table()).getAllByRole('button')).toHaveLength(2);
    await userEvent.click(screen.getByText('Eligible sample'));
    expect(within(table()).getAllByRole('button')).toHaveLength(1);
    expect(screen.getByText('Issues in the median')).toBeInTheDocument();
    await userEvent.click(screen.getByText('Excluded from median'));
    expect(within(table()).getAllByRole('button')).toHaveLength(1);
    expect(within(table()).getByText('Missing start')).toBeInTheDocument();
    await userEvent.click(screen.getByText('Throughput'));
    expect(within(table()).getAllByRole('button')).toHaveLength(2);
    await userEvent.click(screen.getByRole('button', { name: 'Missing start (1)' }));
    expect(within(table()).getAllByRole('button')).toHaveLength(1);
  });

  it('reports no median and an empty range for an invisible report', async () => {
    setup(
      vi.fn(async () =>
        report({
          throughput: 0n,
          medianCycleTimeMs: undefined,
          eligibleSampleSize: 0n,
          excludedCount: 0n,
          issues: [],
          lastProcessedEventAtMs: undefined,
        }),
      ),
    );
    await screen.findByText('No processed events for visible issues.');
    expect(document.getElementById('insights-throughput')).toHaveTextContent('0');
    expect(document.getElementById('insights-median')).toHaveTextContent('No median');
    expect(screen.queryByText('Browser completion')).not.toBeInTheDocument();
    expect(screen.getByText('No matching issues in this range.')).toBeInTheDocument();
  });

  it('flags an incomplete report', async () => {
    setup(vi.fn(async () => report({ complete: false })));
    expect(await screen.findByText('Catching up: this report is incomplete.')).toBeInTheDocument();
  });

  it('clears the report when a later run fails', async () => {
    const getBoardInsights = vi.fn().mockResolvedValueOnce(report()).mockRejectedValueOnce(new Error('Access revoked'));
    setup(getBoardInsights);
    await screen.findByText('Complete history.');
    await run();
    expect(await screen.findByRole('alert')).toHaveTextContent('Access revoked');
    expect(document.getElementById('insights-throughput')).toBeNull();
    expect(screen.queryByRole('table')).not.toBeInTheDocument();
    expect(screen.queryByText(/Last processed event/)).not.toBeInTheDocument();
  });

  it('runs again for the same range', async () => {
    const getBoardInsights = vi.fn(async () => report());
    setup(getBoardInsights);
    await screen.findByText('Complete history.');
    await userEvent.click(screen.getByRole('button', { name: 'Run report' }));
    await screen.findByText('Complete history.');
    expect(getBoardInsights).toHaveBeenCalledTimes(2);
  });

  it('formats durations', () => {
    expect(formatDuration(30 * 60_000)).toBe('30 min');
    expect(formatDuration(120 * 60_000)).toBe('2 h');
  });
});
