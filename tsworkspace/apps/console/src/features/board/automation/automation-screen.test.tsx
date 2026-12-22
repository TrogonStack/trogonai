import { create, type MessageInitShape } from '@bufbuild/protobuf';
import { Code, ConnectError } from '@connectrpc/connect';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { board } from '@trogonai/proto';
import { describe, expect, it, vi } from 'vitest';

import type { BoardClient } from '../client';
import { BoardClientProvider } from '../context';
import { AutomationScreen } from './automation-screen';

type Request = Record<string, unknown>;

// A small in-memory Board: it keeps one rule, the links and the evidence the way the server would.
function fakeBoard(initial?: MessageInitShape<typeof board.GitHubAutomationSnapshotSchema>) {
  let snapshot = create(board.GitHubAutomationSnapshotSchema, initial);
  const calls: { method: string; request: Request }[] = [];
  const client = {
    getGitHubAutomation: vi.fn(async (request: Request) => {
      calls.push({ method: 'get', request });
      return snapshot;
    }),
    saveGitHubAutomationRule: vi.fn(async (request: { ifRevision: bigint; rule: board.GitHubAutomationRule }) => {
      calls.push({ method: 'saveRule', request });
      const rule = create(board.GitHubAutomationRuleSchema, { ...request.rule, revision: request.ifRevision + 1n });
      snapshot = create(board.GitHubAutomationSnapshotSchema, { ...snapshot, rule });
      return rule;
    }),
    saveGitHubIssueLink: vi.fn(
      async (request: Request & { issueId: string; repositoryId: bigint; pullNumber: bigint }) => {
        calls.push({ method: 'saveLink', request });
        const link = create(board.GitHubIssueLinkSchema, {
          issueId: request.issueId,
          repositoryId: request.repositoryId,
          pullNumber: request.pullNumber,
          role: request.role as string,
          confirmed: request.confirmed as boolean,
          revision: 1n,
        });
        snapshot = create(board.GitHubAutomationSnapshotSchema, { ...snapshot, links: [...snapshot.links, link] });
        return link;
      },
    ),
    revokeGitHubIssueLink: vi.fn(async (request: Request) => {
      calls.push({ method: 'revoke', request });
      snapshot = create(board.GitHubAutomationSnapshotSchema, { ...snapshot, links: [] });
      return create(board.GitHubAutomationRevokedSchema, {});
    }),
    reevaluateGitHubAutomation: vi.fn(async (request: Request) => {
      calls.push({ method: 'reevaluate', request });
      snapshot = create(board.GitHubAutomationSnapshotSchema, {
        ...snapshot,
        pendingVerifications: [
          create(board.GitHubPendingVerificationSchema, {
            repositoryId: 42n,
            pullNumber: 7n,
            reason: 'current pull request state has not been observed',
          }),
        ],
      });
      return snapshot;
    }),
  };
  return { client: client as unknown as BoardClient, calls };
}

function renderScreen(client: BoardClient, issueId?: string) {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return render(
    <QueryClientProvider client={queryClient}>
      <BoardClientProvider client={client}>
        <AutomationScreen boardId="brd-1" issueId={issueId} />
      </BoardClientProvider>
    </QueryClientProvider>,
  );
}

describe('AutomationScreen', () => {
  it('saves the rule, links a pull request, re-evaluates, and keeps the rule after a reload', async () => {
    const user = userEvent.setup();
    const { client, calls } = fakeBoard();
    const first = renderScreen(client, 'iss-1');
    await screen.findByRole('button', { name: 'Save rule' });
    await user.click(screen.getByLabelText('Enabled'));
    await user.type(screen.getByLabelText('GitHub integration ID'), 'app');
    await user.type(screen.getByLabelText('Rule repository ID'), '42');
    expect(screen.getByLabelText('Allowed base branch')).toHaveValue('main');
    await user.clear(screen.getByLabelText('Required approvals'));
    await user.type(screen.getByLabelText('Required approvals'), '1');
    await user.selectOptions(screen.getByLabelText('Draft base status'), 'In progress');
    await user.type(screen.getByLabelText('Draft step'), 'implementing-step');
    await user.selectOptions(screen.getByLabelText('Ready for review base status'), 'In review');
    await user.type(screen.getByLabelText('Ready for review step'), 'review-step');
    await user.selectOptions(screen.getByLabelText('Merged base status'), 'Done');
    await user.type(screen.getByLabelText('Merged step'), 'done-step');
    await user.click(screen.getByRole('button', { name: 'Save rule' }));
    expect(await screen.findByText('GitHub automation rule saved')).toBeInTheDocument();
    const saved = calls.find((call) => call.method === 'saveRule')!.request as unknown as {
      boardId: string;
      ifRevision: bigint;
      rule: board.GitHubAutomationRule;
    };
    expect(saved.boardId).toBe('brd-1');
    expect(saved.ifRevision).toBe(0n);
    expect(saved.rule).toMatchObject({
      id: 'github-default',
      enabled: true,
      integrationId: 'app',
      repositoryId: 42n,
      allowedBaseBranch: 'main',
      requiredApprovals: 1,
    });
    expect(saved.rule.reviewTarget).toMatchObject({ baseStatus: board.IssueStatus.IN_REVIEW, stepId: 'review-step' });
    expect(saved.rule.mergeTarget).toMatchObject({ baseStatus: board.IssueStatus.DONE, stepId: 'done-step' });

    expect(screen.getByLabelText('Issue ID')).toHaveValue('iss-1');
    await user.clear(screen.getByLabelText('Link repository ID'));
    await user.type(screen.getByLabelText('Link repository ID'), '42');
    await user.type(screen.getByLabelText('Pull request number'), '7');
    await user.selectOptions(screen.getByLabelText('Role'), 'Closing');
    expect(screen.getByLabelText('Confirmed by a maintainer')).toBeChecked();
    await user.click(screen.getByRole('button', { name: 'Save link' }));
    expect(await screen.findByText('GitHub pull request link saved')).toBeInTheDocument();
    expect(await screen.findByText(/#7 · issue iss-1 · closing · confirmed/)).toBeInTheDocument();
    expect(calls.find((call) => call.method === 'saveLink')!.request).toMatchObject({
      issueId: 'iss-1',
      repositoryId: 42n,
      pullNumber: 7n,
      role: 'closing',
      confirmed: true,
      ifRevision: 0n,
    });

    await user.click(screen.getByRole('button', { name: 'Re-evaluate current evidence' }));
    expect(await screen.findByText('GitHub automation re-evaluated')).toBeInTheDocument();
    expect(
      await screen.findByText(/pending verification: current pull request state has not been observed/),
    ).toBeInTheDocument();
    expect(calls.find((call) => call.method === 'reevaluate')!.request).toMatchObject({ issueId: 'iss-1' });

    first.unmount();
    renderScreen(client, 'iss-1');
    await screen.findByRole('button', { name: 'Save rule' });
    expect(screen.getByLabelText('Rule repository ID')).toHaveValue(42);
    expect(screen.getByLabelText('Ready for review step')).toHaveValue('review-step');
    expect(await screen.findByText(/#7 · issue iss-1 · closing · confirmed/)).toBeInTheDocument();
    expect(
      screen.getByText(/pending verification: current pull request state has not been observed/),
    ).toBeInTheDocument();
  });

  it('sends the stored rule revision when it replaces the rule', async () => {
    const user = userEvent.setup();
    const rule = create(board.GitHubAutomationRuleSchema, {
      id: 'rule-9',
      integrationId: 'app',
      repositoryId: 42n,
      allowedBaseBranch: 'trunk',
      revision: 4n,
    });
    const { client, calls } = fakeBoard({ rule });
    renderScreen(client);
    await screen.findByRole('button', { name: 'Save rule' });
    await user.click(screen.getByRole('button', { name: 'Save rule' }));
    await screen.findByText('GitHub automation rule saved');
    expect(calls.find((call) => call.method === 'saveRule')!.request).toMatchObject({
      ifRevision: 4n,
      rule: { id: 'rule-9', allowedBaseBranch: 'trunk' },
    });
  });

  it('does not save a rule with an invalid repository or approval count', async () => {
    const user = userEvent.setup();
    const { client, calls } = fakeBoard();
    renderScreen(client);
    await screen.findByRole('button', { name: 'Save rule' });
    await user.type(screen.getByLabelText('GitHub integration ID'), 'app');
    await user.type(screen.getByLabelText('Rule repository ID'), '0');
    await user.clear(screen.getByLabelText('Required approvals'));
    await user.type(screen.getByLabelText('Required approvals'), '40');
    await user.click(screen.getByRole('button', { name: 'Save rule' }));
    expect(await screen.findByText('Enter a positive repository ID')).toBeInTheDocument();
    expect(screen.getByText('Enter a whole number from 0 to 32')).toBeInTheDocument();
    expect(calls.some((call) => call.method === 'saveRule')).toBe(false);
  });

  it('revokes a link with its revision', async () => {
    const user = userEvent.setup();
    const link = create(board.GitHubIssueLinkSchema, {
      issueId: 'iss-1',
      repositoryId: 42n,
      pullNumber: 7n,
      role: 'closing',
      confirmed: true,
      revision: 3n,
    });
    const { client, calls } = fakeBoard({ links: [link] });
    renderScreen(client);
    await user.click(await screen.findByRole('button', { name: 'Revoke' }));
    await screen.findByText('No pull request links.');
    expect(calls.find((call) => call.method === 'revoke')!.request).toMatchObject({
      issueId: 'iss-1',
      repositoryId: 42n,
      pullNumber: 7n,
      ifRevision: 3n,
    });
  });

  it('lists verified pull requests, audit decisions and assignee notifications', async () => {
    const { client } = fakeBoard({
      pullRequests: [
        create(board.GitHubPullRequestObservationSchema, {
          pullNumber: 7n,
          state: 'open',
          draft: true,
          baseBranch: 'main',
          headSha: '0123456789abcdef0123',
        }),
      ],
      audits: [
        create(board.GitHubAutomationAuditSchema, {
          sequence: 1n,
          pullNumber: 7n,
          trigger: 'webhook',
          outcome: 'applied',
          reason: 'rule matched',
          previousStatus: board.IssueStatus.TODO,
          resultingStatus: board.IssueStatus.IN_PROGRESS,
          ruleVersion: 2n,
        }),
      ],
      notifications: [create(board.GitHubAutomationNotificationSchema, { id: 'n1', assignee: 'ada', pullNumber: 7n })],
    });
    renderScreen(client);
    expect(await screen.findByText('#7 · open · draft · main · 0123456789ab')).toBeInTheDocument();
    expect(screen.getByText('#7 · webhook · applied · rule matched · Todo → In progress · rule 2')).toBeInTheDocument();
    expect(screen.getByText('@ada · #7 · pending')).toBeInTheDocument();
  });

  it('shows only the denial for a reader without permission', async () => {
    const client = {
      getGitHubAutomation: async () => {
        throw new ConnectError('permission denied', Code.PermissionDenied);
      },
    } as unknown as BoardClient;
    renderScreen(client);
    const alert = await screen.findByRole('alert');
    expect(alert).toHaveTextContent(/permission|denied/i);
    expect(screen.queryByLabelText('GitHub integration ID')).not.toBeInTheDocument();
    await waitFor(() => expect(within(document.body).queryByText('Save rule')).not.toBeInTheDocument());
  });
});
