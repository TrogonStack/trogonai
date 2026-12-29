import { create, fromBinary, toBinary } from '@bufbuild/protobuf';
import { Code, ConnectError } from '@connectrpc/connect';
import { onlineManager, QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { teamCollaboration, teamInput, teamRole, teamWork } from '@trogonai/proto';
import { afterEach, expect, it, vi } from 'vitest';

import type {
  ActivityClient,
  AgentPresence,
  AutomaticWorkStatus,
  HandoffActivity,
  HandoffDecision,
  HandoffEntry,
  HandoffHistory,
} from './activity-client';
import { activityRefresh, HandoffActivityPanel } from './handoff-activity';
import { sessionInputQuestion } from './session-input-display';

const pollMs = 30;

const projectId = 'shop.eu';
const teamId = 'checkout.*';
const activityRoute = window.location.origin + '/trogonai.teams.v1alpha1.TeamCollaborationService/GetActivity';
const controlRoute = window.location.origin + '/trogonai.teams.v1alpha1.TeamCollaborationService/ControlHandoff';
const roleGrantRoute = window.location.origin + '/trogonai.teams.v1alpha1.TeamRoleService/GetRoleGrant';
const sessionInputRoute = window.location.origin + '/trogonai.teams.v1alpha1.TeamInputService/GetSessionInput';
const agentRevision = 9007199254740993n;
const grantRevision = 9007199254740993n;
const grantExpiresAtMs = 4_102_444_800_000n;
const sessionInputExpiresAtMs = 4_102_444_800_000n;

function entry({
  handoffId = 'handoff-1',
  senderAgentId = 'agent:quinn',
  recipientAgentId = 'agent:remy',
  status = 'queued',
  replyTo = 'msg-9',
  revision = 9007199254740993n,
  timestampMs = 1_700_000_000_000n,
} = {}) {
  return { handoffId, senderAgentId, recipientAgentId, status, replyTo, revision, timestampMs };
}

function presenceAgent({
  agentId = 'agent:remy',
  revision = agentRevision,
}: {
  agentId?: string;
  revision?: bigint;
} = {}): AgentPresence {
  return {
    agentId,
    agentRevision: revision,
    availability: 'ready',
    condition: '',
    deliveryCapability: 'on_user_prompt',
    expiresAtMs: BigInt(Date.now() + 60_000),
  };
}

function activityReply({
  entries = [entry()],
  agents = [],
  canControl = true,
  canManageWork = false,
  canManageRoles = false,
  canManageDelegations = false,
  sessionToolPermissionsEnabled = false,
  sessionInputEnabled = false,
}: {
  entries?: ReturnType<typeof entry>[];
  agents?: ReturnType<typeof presenceAgent>[];
  canControl?: boolean;
  canManageWork?: boolean;
  canManageRoles?: boolean;
  canManageDelegations?: boolean;
  sessionToolPermissionsEnabled?: boolean;
  sessionInputEnabled?: boolean;
} = {}) {
  const body = toBinary(
    teamCollaboration.GetActivityResponseSchema,
    create(teamCollaboration.GetActivityResponseSchema, {
      entries,
      agents,
      canControl,
      canManageWork,
      canManageRoles,
      canManageDelegations,
      sessionToolPermissionsEnabled,
      sessionInputEnabled,
    }),
  );
  return new Response(Uint8Array.from(body), { headers: { 'content-type': 'application/proto' } });
}

function preparedInputEntry() {
  return {
    ...entry({
      handoffId: 'handoff-prepared',
      status: 'prepared',
      replyTo: '',
    }),
    reservedTurns: 1,
    turnLimit: 3,
  };
}

function sessionInputReply({
  requestId = 'req-1',
  handoffId = 'handoff-prepared',
  revision = 3n,
  state = 'pending',
  choice,
}: {
  requestId?: string;
  handoffId?: string;
  revision?: bigint;
  state?: 'pending' | 'answered' | 'declined' | 'expired' | 'withdrawn';
  choice?: 'correctness' | 'security' | 'performance';
} = {}) {
  const body = toBinary(
    teamInput.GetSessionInputResponseSchema,
    create(teamInput.GetSessionInputResponseSchema, {
      input: {
        requestId,
        handoffId,
        revision,
        expiresAtMs: sessionInputExpiresAtMs,
        state,
        ...(choice ? { choice } : {}),
      },
    }),
  );
  return new Response(Uint8Array.from(body), { headers: { 'content-type': 'application/proto' } });
}

function roleGrantReply({
  agentId = 'agent:remy',
  revision = grantRevision,
}: {
  agentId?: string;
  revision?: bigint;
} = {}) {
  const body = toBinary(
    teamRole.GetRoleGrantResponseSchema,
    create(teamRole.GetRoleGrantResponseSchema, {
      grant: {
        agentId: { value: agentId },
        agentRevision,
        revision,
        roles: ['author', 'reviewer'],
        capabilities: ['verify', 'ship'],
        claimCapacity: 8n,
        expiresAtMs: grantExpiresAtMs,
      },
    }),
  );
  return new Response(Uint8Array.from(body), { headers: { 'content-type': 'application/proto' } });
}

function controlReply(value = entry({ status: 'paused', revision: 9007199254740994n })) {
  const body = toBinary(
    teamCollaboration.ControlHandoffResponseSchema,
    create(teamCollaboration.ControlHandoffResponseSchema, { entry: value }),
  );
  return new Response(Uint8Array.from(body), { headers: { 'content-type': 'application/proto' } });
}

function page(onUnauthenticated = vi.fn(), memberIds?: string[], queries = new QueryClient()) {
  return (
    <QueryClientProvider client={queries}>
      <HandoffActivityPanel
        project={projectId}
        teamId={teamId}
        tag="current"
        memberIds={memberIds}
        onUnauthenticated={onUnauthenticated}
      />
    </QueryClientProvider>
  );
}

afterEach(() => {
  activityRefresh.intervalMs = 5_000;
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  onlineManager.setOnline(true);
});

it('loads activity over session-bound Connect without private bodies or browser credentials', async () => {
  const request = vi.fn<typeof fetch>().mockResolvedValueOnce(activityReply());
  vi.stubGlobal('fetch', request);
  render(page());
  const list = await screen.findByRole('list', { name: 'Handoff activity' });
  expect(within(list).getByText('handoff-1')).toBeVisible();
  expect(within(list).getByText('queued')).toBeVisible();
  expect(within(list).getByText(/agent:quinn/)).toBeVisible();
  expect(within(list).getByText(/agent:remy/)).toBeVisible();
  expect(within(list).getByText(/msg-9/)).toBeVisible();
  expect(screen.getByRole('button', { name: 'Pause' })).toBeVisible();
  expect(screen.getByRole('button', { name: 'Cancel' })).toBeVisible();
  expect(request).toHaveBeenCalledExactlyOnceWith(
    activityRoute,
    expect.objectContaining({
      method: 'POST',
      credentials: 'same-origin',
      mode: 'same-origin',
      cache: 'no-store',
      redirect: 'error',
    }),
  );
  const init = request.mock.calls[0][1]!;
  const headers = new Headers(init.headers);
  expect(headers.get('content-type')).toBe('application/proto');
  expect(headers.get('connect-protocol-version')).toBe('1');
  expect(headers.get('trogonai-session')).toBe('current');
  expect(headers.has('authorization')).toBe(false);
  expect(fromBinary(teamCollaboration.GetActivityRequestSchema, init.body as Uint8Array)).toEqual(
    create(teamCollaboration.GetActivityRequestSchema, {
      projectId: { value: projectId },
      teamId: { value: teamId },
    }),
  );
});

it.each([
  ['accepted', ['Pause', 'Request review', 'Cancel']],
  ['queued', ['Pause', 'Request review', 'Cancel']],
  ['paused', ['Resume', 'Request review', 'Cancel']],
  ['awaiting_review', ['Approve delivery', 'Cancel']],
  ['turns_exhausted', []],
  ['retirement_ready', []],
  ['retired', []],
  ['turn_retry_ready', []],
  ['turn_retry_approved', []],
  ['turn_reserved', []],
  ['acknowledged', []],
  ['completed', []],
  ['cancelled', []],
] as const)('offers controls only for actionable %s handoffs', async (status, labels) => {
  vi.stubGlobal('fetch', vi.fn<typeof fetch>().mockResolvedValueOnce(activityReply({ entries: [entry({ status })] })));
  render(page());
  await screen.findByText('handoff-1');
  const offered = new Set<string>(labels);
  for (const label of [
    'Pause',
    'Resume',
    'Cancel',
    'Request review',
    'Approve delivery',
    'Retire',
    'Approve turn 2',
    'Approve turn 3',
  ]) {
    if (offered.has(label)) expect(screen.getByRole('button', { name: label })).toBeVisible();
    else expect(screen.queryByRole('button', { name: label })).toBeNull();
  }
});

it('explains an exhausted handoff without claiming the last turn finished', async () => {
  const request = entry({
    handoffId: 'msg-9',
    senderAgentId: 'agent:remy',
    recipientAgentId: 'agent:quinn',
    replyTo: '',
  });
  const reply = entry({ status: 'turns_exhausted' });
  const client = mockActivity({
    getActivity: vi.fn(async () => ({ entries: [request, reply], canControl: true, canManageWork: false, agents: [] })),
    getHandoffHistory: vi.fn(async () => historyPage({ decisions: [] })),
  });
  render(panel({ client }));
  const list = await screen.findByRole('list', { name: 'Handoff activity' });
  expect(within(list).getByText('No automatic turns remaining')).toBeVisible();
  expect(within(list).getByText(/The last turn may still be running/)).toHaveTextContent('Check the bound Session');
  fireEvent.click(within(list).getAllByRole('button', { name: 'Decision history' })[0]!);
  const exchange = await screen.findByRole('region', { name: 'Correlated handoff exchange' });
  expect(within(exchange).getByText('No automatic turns remaining')).toBeVisible();
  expect(screen.queryByText('turns_exhausted')).toBeNull();
  expect(screen.queryByRole('button', { name: 'Retire' })).toBeNull();
});

function retirementReady(overrides: Partial<HandoffEntry> = {}): HandoffEntry {
  return {
    ...entry({
      handoffId: 'msg-exhausted',
      senderAgentId: 'agent:quinn',
      recipientAgentId: 'agent:remy',
      status: 'retirement_ready',
      replyTo: '',
    }),
    reservedTurns: 3,
    turnLimit: 3,
    ...overrides,
  };
}

it('offers retire only for an exhausted original retirement_ready handoff', async () => {
  const client = mockActivity({
    getActivity: vi.fn(async () => ({
      agents: [],
      canControl: true,
      canManageWork: false,
      entries: [retirementReady()],
    })),
  });
  render(panel({ client }));
  const list = await screen.findByRole('list', { name: 'Handoff activity' });
  expect(within(list).getByLabelText('Ready to retire')).toHaveTextContent('Ready to retire');
  expect(within(list).getByText(/before you unblock the inbox/)).toBeVisible();
  expect(within(list).getByLabelText('Automatic turns reserved')).toHaveTextContent('3 of 3');
  expect(screen.getByRole('button', { name: 'Retire' })).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Cancel' })).toBeNull();
  expect(screen.queryByRole('button', { name: 'Pause' })).toBeNull();
  expect(screen.queryByText('retirement_ready')).toBeNull();
});

it.each([
  {
    name: 'generic turns_exhausted',
    entry: retirementReady({ status: 'turns_exhausted' }),
  },
  {
    name: 'reply metadata',
    entry: retirementReady({ replyTo: 'msg-prior' }),
  },
  {
    name: 'incomplete turn pair',
    entry: retirementReady({ reservedTurns: 2 }),
  },
  {
    name: 'requested Work',
    entry: retirementReady({
      requestedWork: { roleId: 'reviewer', budget: 10n, requiredCapabilities: [] },
    }),
  },
  {
    name: 'automatic Work',
    entry: retirementReady({
      automaticTaskId: 'a'.repeat(32),
      requestedWork: { roleId: 'reviewer', budget: 10n, requiredCapabilities: [] },
    }),
  },
] as const)('keeps retire disabled for $name', async ({ entry: row }) => {
  const client = mockActivity({
    getActivity: vi.fn(async () => ({
      agents: [],
      canControl: true,
      canManageWork: false,
      entries: [row],
    })),
  });
  render(panel({ client }));
  await screen.findByText(row.handoffId);
  expect(screen.queryByRole('button', { name: 'Retire' })).toBeNull();
});

it('hides retire when the viewer cannot control handoffs', async () => {
  const client = mockActivity({
    getActivity: vi.fn(async () => ({
      agents: [],
      canControl: false,
      canManageWork: false,
      entries: [retirementReady()],
    })),
  });
  render(panel({ client }));
  await screen.findByLabelText('Ready to retire');
  expect(screen.queryByRole('button', { name: 'Retire' })).toBeNull();
});

function turnRetryReady(overrides: Partial<HandoffEntry> = {}): HandoffEntry {
  return {
    ...entry({
      handoffId: 'msg-retry',
      senderAgentId: 'agent:quinn',
      recipientAgentId: 'agent:remy',
      status: 'turn_retry_ready',
      replyTo: 'msg-prior',
    }),
    reservedTurns: 1,
    turnLimit: 3,
    ...overrides,
  };
}

it.each([
  { reservedTurns: 1, label: 'Approve turn 2', action: 'approve_turn_2' as const },
  { reservedTurns: 2, label: 'Approve turn 3', action: 'approve_turn_3' as const },
])(
  'offers $label for turn_retry_ready with reservedTurns $reservedTurns of 3, including replies',
  async ({ reservedTurns, label }) => {
    const client = mockActivity({
      getActivity: vi.fn(async () => ({
        agents: [],
        canControl: true,
        canManageWork: false,
        entries: [turnRetryReady({ reservedTurns })],
      })),
    });
    render(panel({ client }));
    const list = await screen.findByRole('list', { name: 'Handoff activity' });
    expect(within(list).getByLabelText('Waiting for retry approval')).toHaveTextContent('Waiting for retry approval');
    expect(within(list).getByText(/previous provider outcome may be unknown/i)).toBeVisible();
    expect(within(list).getByLabelText('Automatic turns reserved')).toHaveTextContent(`${reservedTurns} of 3`);
    expect(screen.getByRole('button', { name: label })).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Retire' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Cancel' })).toBeNull();
    expect(screen.queryByText('turn_retry_ready')).toBeNull();
  },
);

it.each([
  {
    name: 'turn_retry_approved',
    entry: turnRetryReady({ status: 'turn_retry_approved', reservedTurns: 1 }),
    aria: 'Next attempt authorized',
    copy: /authorized one more automatic attempt/i,
  },
  {
    name: 'turn_reserved',
    entry: turnRetryReady({ status: 'turn_reserved', reservedTurns: 1 }),
    aria: 'Turn reserved',
    copy: /provider call may still be outstanding/i,
  },
  {
    name: 'wrong reserved count',
    entry: turnRetryReady({ reservedTurns: 3 }),
    aria: 'Waiting for retry approval',
    copy: /previous provider outcome may be unknown/i,
  },
  {
    name: 'other turn limit',
    entry: turnRetryReady({ turnLimit: 2 }),
    aria: 'Waiting for retry approval',
    copy: /previous provider outcome may be unknown/i,
  },
] as const)('keeps turn retry approval disabled for $name', async ({ entry: row, aria, copy }) => {
  const client = mockActivity({
    getActivity: vi.fn(async () => ({
      agents: [],
      canControl: true,
      canManageWork: false,
      entries: [row],
    })),
  });
  render(panel({ client }));
  const list = await screen.findByRole('list', { name: 'Handoff activity' });
  expect(within(list).getByLabelText(aria)).toBeVisible();
  expect(within(list).getByText(copy)).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Approve turn 2' })).toBeNull();
  expect(screen.queryByRole('button', { name: 'Approve turn 3' })).toBeNull();
});

it('offers turn retry approval for a role-addressed original without reply metadata', async () => {
  const client = mockActivity({
    getActivity: vi.fn(async () => ({
      agents: [],
      canControl: true,
      canManageWork: false,
      entries: [
        turnRetryReady({
          replyTo: '',
          reservedTurns: 2,
          requestedWork: { roleId: 'reviewer', budget: 10n, requiredCapabilities: [] },
        }),
      ],
    })),
  });
  render(panel({ client }));
  expect(await screen.findByRole('button', { name: 'Approve turn 3' })).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Approve turn 2' })).toBeNull();
});

it('hides turn retry approval when the viewer cannot control handoffs', async () => {
  const client = mockActivity({
    getActivity: vi.fn(async () => ({
      agents: [],
      canControl: false,
      canManageWork: false,
      entries: [turnRetryReady()],
    })),
  });
  render(panel({ client }));
  await screen.findByLabelText('Waiting for retry approval');
  expect(screen.queryByRole('button', { name: 'Approve turn 2' })).toBeNull();
});

it('requires a reason and warns before approving a turn retry with the observed revision', async () => {
  const approved = turnRetryReady({ status: 'turn_retry_approved', revision: 9007199254740994n });
  const client = mockActivity({
    getActivity: vi
      .fn()
      .mockResolvedValueOnce({
        agents: [],
        canControl: true,
        canManageWork: false,
        entries: [turnRetryReady()],
      })
      .mockResolvedValue({
        agents: [],
        canControl: true,
        canManageWork: false,
        entries: [approved],
      }),
    controlHandoff: vi.fn(async () => approved),
    getHandoffHistory: vi.fn(async () =>
      historyPage({
        decisions: [
          decision({
            action: 'approve_turn_2',
            reason: 'I verified the previous call stopped.',
            revision: 9007199254740994n,
          }),
        ],
      }),
    ),
  });
  render(panel({ client }));
  await screen.findByRole('button', { name: 'Approve turn 2' });
  fireEvent.click(screen.getByRole('button', { name: 'Approve turn 2' }));
  const dialog = within(await screen.findByRole('dialog'));
  expect(dialog.getByText(/msg-retry/)).toBeVisible();
  expect(dialog.getByText(/revision 9007199254740993/)).toBeVisible();
  expect(dialog.getByText(/previous provider outcome may be unknown/i)).toBeVisible();
  expect(dialog.getByText(/verify that call has stopped/i)).toBeVisible();
  expect(dialog.getByText(/one additional attempt/i)).toBeVisible();
  expect(dialog.getByText(/no tool permissions/i)).toBeVisible();
  expect(dialog.getByRole('button', { name: 'Confirm approve turn 2' })).toBeDisabled();
  fireEvent.change(dialog.getByLabelText('Reason'), { target: { value: 'invalid\nreason' } });
  expect(dialog.getByRole('button', { name: 'Confirm approve turn 2' })).toBeDisabled();
  fireEvent.change(dialog.getByLabelText('Reason'), {
    target: { value: 'I verified the previous call stopped.' },
  });
  fireEvent.click(dialog.getByRole('button', { name: 'Confirm approve turn 2' }));
  await waitFor(() =>
    expect(client.controlHandoff).toHaveBeenCalledWith(
      expect.objectContaining({
        handoffId: 'msg-retry',
        action: 'approve_turn_2',
        reason: 'I verified the previous call stopped.',
        expectedRevision: 9007199254740993n,
      }),
    ),
  );
  expect(await screen.findByLabelText('Next attempt authorized')).toHaveTextContent('Next attempt authorized');
  expect(screen.queryByRole('button', { name: 'Approve turn 2' })).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'Decision history' }));
  const history = await screen.findByRole('list', { name: 'Handoff decision history' });
  expect(within(history).getByText('Approve turn 2')).toBeVisible();
  expect(within(history).getByText('I verified the previous call stopped.')).toBeVisible();
});

it('requires a reason and warns before retiring with the observed revision', async () => {
  const retired = retirementReady({ status: 'retired', revision: 9007199254740994n });
  const client = mockActivity({
    getActivity: vi
      .fn()
      .mockResolvedValueOnce({
        agents: [],
        canControl: true,
        canManageWork: false,
        entries: [retirementReady()],
      })
      .mockResolvedValue({
        agents: [],
        canControl: true,
        canManageWork: false,
        entries: [retired],
      }),
    controlHandoff: vi.fn(async () => retired),
    getHandoffHistory: vi.fn(async () =>
      historyPage({
        decisions: [
          decision({
            action: 'retire',
            reason: 'The recipient stopped after three attempts.',
            revision: 9007199254740994n,
          }),
        ],
      }),
    ),
  });
  render(panel({ client }));
  await screen.findByRole('button', { name: 'Retire' });
  fireEvent.click(screen.getByRole('button', { name: 'Retire' }));
  const dialog = within(await screen.findByRole('dialog'));
  expect(dialog.getByText(/msg-exhausted/)).toBeVisible();
  expect(dialog.getByText(/revision 9007199254740993/)).toBeVisible();
  expect(dialog.getByText(/permanently closes it without acknowledgment/i)).toBeVisible();
  expect(dialog.getByText(/cannot undo external actions/i)).toBeVisible();
  expect(dialog.getByText(/Check the stopped Session first/i)).toBeVisible();
  expect(dialog.getByRole('button', { name: 'Confirm retire' })).toBeDisabled();
  fireEvent.change(dialog.getByLabelText('Reason'), { target: { value: 'two\nlines' } });
  expect(dialog.getByRole('alert')).toHaveTextContent('single-line reason');
  expect(dialog.getByRole('button', { name: 'Confirm retire' })).toBeDisabled();
  fireEvent.change(dialog.getByLabelText('Reason'), {
    target: { value: 'The recipient stopped after three attempts.' },
  });
  fireEvent.click(dialog.getByRole('button', { name: 'Confirm retire' }));
  await waitFor(() =>
    expect(client.controlHandoff).toHaveBeenCalledWith(
      expect.objectContaining({
        handoffId: 'msg-exhausted',
        action: 'retire',
        reason: 'The recipient stopped after three attempts.',
        expectedRevision: 9007199254740993n,
      }),
    ),
  );
  expect(await screen.findByLabelText('Retired handoff')).toHaveTextContent('Retired');
  expect(screen.queryByRole('button', { name: 'Retire' })).toBeNull();
  expect(screen.queryByText('retired')).toBeNull();
  expect(screen.queryByText('acknowledged')).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'Decision history' }));
  const history = await screen.findByRole('list', { name: 'Handoff decision history' });
  expect(within(history).getByText('Retire')).toBeVisible();
  expect(within(history).getByText('The recipient stopped after three attempts.')).toBeVisible();
});

it('surfaces a control conflict when retire fails against a changed revision', async () => {
  const client = mockActivity({
    getActivity: vi.fn(async () => ({
      agents: [],
      canControl: true,
      canManageWork: false,
      entries: [retirementReady()],
    })),
    controlHandoff: vi.fn(async () => {
      throw new ConnectError('revision mismatch', Code.FailedPrecondition);
    }),
  });
  render(panel({ client }));
  fireEvent.click(await screen.findByRole('button', { name: 'Retire' }));
  const dialog = within(await screen.findByRole('dialog'));
  fireEvent.change(dialog.getByLabelText('Reason'), { target: { value: 'Release blocked inbox' } });
  fireEvent.click(dialog.getByRole('button', { name: 'Confirm retire' }));
  expect(await dialog.findByRole('alert')).toHaveTextContent('This handoff changed. Refresh and try again.');
  expect(dialog.queryByText(/revision mismatch/i)).toBeNull();
});

it('hides controls when the viewer cannot control handoffs', async () => {
  vi.stubGlobal('fetch', vi.fn<typeof fetch>().mockResolvedValueOnce(activityReply({ canControl: false })));
  render(page());
  await screen.findByText('handoff-1');
  expect(screen.queryByRole('button', { name: 'Pause' })).toBeNull();
  expect(screen.queryByRole('button', { name: 'Request review' })).toBeNull();
  expect(screen.queryByRole('button', { name: 'Cancel' })).toBeNull();
});

it('requires confirmation before pausing and reuses the request id on retry', async () => {
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(activityReply())
    .mockResolvedValueOnce(Response.json({ code: 'unavailable', message: 'temporary' }, { status: 503 }))
    .mockResolvedValueOnce(controlReply())
    .mockResolvedValueOnce(activityReply({ entries: [entry({ status: 'paused', revision: 9007199254740994n })] }));
  vi.stubGlobal('fetch', request);
  render(page());
  await screen.findByText('handoff-1');
  fireEvent.click(screen.getByRole('button', { name: 'Pause' }));
  const dialog = within(await screen.findByRole('dialog'));
  expect(dialog.getByText(/9007199254740993/)).toBeVisible();
  expect(request.mock.calls.filter(([path]) => path === controlRoute)).toHaveLength(0);
  expect(dialog.getByRole('button', { name: 'Confirm pause' })).toBeDisabled();
  fireEvent.change(dialog.getByLabelText('Reason'), { target: { value: 'Check the release' } });
  await dialog.findByRole('button', { name: 'Confirm pause' }).then((button) => fireEvent.click(button));
  expect(await dialog.findByRole('alert')).toHaveTextContent('unavailable');
  await dialog.findByRole('button', { name: 'Confirm pause' }).then((button) => fireEvent.click(button));
  await waitFor(() => expect(request.mock.calls.filter(([path]) => path === controlRoute)).toHaveLength(2));
  const first = fromBinary(
    teamCollaboration.ControlHandoffRequestSchema,
    request.mock.calls.find(([path]) => path === controlRoute)![1]!.body as Uint8Array,
  );
  const second = fromBinary(
    teamCollaboration.ControlHandoffRequestSchema,
    request.mock.calls.filter(([path]) => path === controlRoute)[1][1]!.body as Uint8Array,
  );
  expect(first).toMatchObject({
    projectId: { value: projectId },
    teamId: { value: teamId },
    handoffId: 'handoff-1',
    expectedRevision: 9007199254740993n,
    action: 'pause',
    reason: 'Check the release',
  });
  expect(first.requestId).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/);
  expect(second.requestId).toBe(first.requestId);
});

it('fails an offline control click without calling the signed endpoint', async () => {
  onlineManager.setOnline(false);
  const client = mockActivity();
  render(panel({ client }));
  await screen.findByText('handoff-1');
  fireEvent.click(screen.getByRole('button', { name: 'Pause' }));
  const dialog = within(await screen.findByRole('dialog'));
  fireEvent.change(dialog.getByLabelText('Reason'), { target: { value: 'Hold for review' } });
  fireEvent.click(dialog.getByRole('button', { name: 'Confirm pause' }));
  expect(await dialog.findByRole('alert')).toHaveTextContent('Handoff activity is unavailable');
  expect(client.controlHandoff).not.toHaveBeenCalled();
});

it('does not replay an offline control after leaving the team scope and reconnecting', async () => {
  onlineManager.setOnline(false);
  const client = mockActivity({
    getActivity: vi.fn(async (_project, team) => ({
      agents: [],
      canControl: true,
      canManageWork: false,
      entries: [entry({ handoffId: team === 'team-b' ? 'handoff-b' : 'handoff-a' })],
    })),
  });
  const queries = new QueryClient();
  const view = render(panel({ client, team: 'team-a', queries }));
  await screen.findByText('handoff-a');
  fireEvent.click(screen.getByRole('button', { name: 'Pause' }));
  const dialog = within(await screen.findByRole('dialog'));
  fireEvent.change(dialog.getByLabelText('Reason'), { target: { value: 'Hold for review' } });
  fireEvent.click(dialog.getByRole('button', { name: 'Confirm pause' }));
  expect(await dialog.findByRole('alert')).toHaveTextContent('Handoff activity is unavailable');
  view.rerender(panel({ client, team: 'team-b', queries }));
  expect(await screen.findByText('handoff-b')).toBeVisible();
  expect(screen.queryByRole('dialog')).toBeNull();
  onlineManager.setOnline(true);
  await act(async () => {});
  expect(client.controlHandoff).not.toHaveBeenCalled();
});

it('requires a fresh click after an offline control failure once back online', async () => {
  onlineManager.setOnline(false);
  const paused = entry({ status: 'paused', revision: 9007199254740994n });
  const client = mockActivity({
    getActivity: vi
      .fn()
      .mockResolvedValueOnce({
        agents: [],
        canControl: true,
        canManageWork: false,
        entries: [entry()],
      })
      .mockResolvedValue({
        agents: [],
        canControl: true,
        canManageWork: false,
        entries: [paused],
      }),
    controlHandoff: vi.fn(async () => paused),
  });
  render(panel({ client }));
  await screen.findByText('handoff-1');
  fireEvent.click(screen.getByRole('button', { name: 'Pause' }));
  const dialog = within(await screen.findByRole('dialog'));
  fireEvent.change(dialog.getByLabelText('Reason'), { target: { value: 'Hold for review' } });
  fireEvent.click(dialog.getByRole('button', { name: 'Confirm pause' }));
  expect(await dialog.findByRole('alert')).toHaveTextContent('Handoff activity is unavailable');
  expect(client.controlHandoff).not.toHaveBeenCalled();

  onlineManager.setOnline(true);
  await act(async () => {});
  expect(client.controlHandoff).not.toHaveBeenCalled();

  fireEvent.click(dialog.getByRole('button', { name: 'Confirm pause' }));
  await waitFor(() => expect(client.controlHandoff).toHaveBeenCalledTimes(1));
  expect(client.controlHandoff).toHaveBeenCalledWith(
    expect.objectContaining({
      project: projectId,
      teamId,
      handoffId: 'handoff-1',
      action: 'pause',
      reason: 'Hold for review',
      expectedRevision: 9007199254740993n,
    }),
  );
  expect(await screen.findByRole('button', { name: 'Resume' })).toBeVisible();
});

it('requires a cancellation reason before confirming cancel', async () => {
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(activityReply())
    .mockResolvedValueOnce(controlReply(entry({ status: 'cancelled', revision: 9007199254740995n })))
    .mockResolvedValueOnce(activityReply({ entries: [] }));
  vi.stubGlobal('fetch', request);
  render(page());
  await screen.findByText('handoff-1');
  fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
  const dialog = within(await screen.findByRole('dialog'));
  expect(dialog.getByRole('button', { name: 'Confirm cancel' })).toBeDisabled();
  fireEvent.change(dialog.getByLabelText('Reason'), { target: { value: 'Operator stop' } });
  fireEvent.click(dialog.getByRole('button', { name: 'Confirm cancel' }));
  await waitFor(() => expect(request.mock.calls.some(([path]) => path === controlRoute)).toBe(true));
  const body = fromBinary(
    teamCollaboration.ControlHandoffRequestSchema,
    request.mock.calls.find(([path]) => path === controlRoute)![1]!.body as Uint8Array,
  );
  expect(body).toMatchObject({ action: 'cancel', reason: 'Operator stop', handoffId: 'handoff-1' });
});

it('requests second-administrator delivery review without exposing private text or tool approvals', async () => {
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(activityReply({ entries: [entry({ status: 'accepted' })] }))
    .mockResolvedValueOnce(controlReply(entry({ status: 'awaiting_review', revision: 9007199254740994n })))
    .mockResolvedValueOnce(
      activityReply({ entries: [entry({ status: 'awaiting_review', revision: 9007199254740994n })] }),
    );
  vi.stubGlobal('fetch', request);
  render(page());
  await screen.findByText('handoff-1');
  fireEvent.click(screen.getByRole('button', { name: 'Request review' }));
  const dialog = within(await screen.findByRole('dialog'));
  expect(dialog.getByText(/different Project administrator/i)).toBeVisible();
  expect(dialog.getByText(/Hold delivery until/i)).toBeVisible();
  expect(dialog.getByText(/grants no tool permissions/i)).toBeVisible();
  expect(dialog.queryByText(/sealed|message body|tool approval/i)).toBeNull();
  expect(dialog.getByRole('button', { name: 'Confirm request review' })).toBeDisabled();
  fireEvent.change(dialog.getByLabelText('Reason'), { target: { value: 'Need a second look' } });
  fireEvent.click(dialog.getByRole('button', { name: 'Confirm request review' }));
  await waitFor(() => expect(request.mock.calls.some(([path]) => path === controlRoute)).toBe(true));
  const body = fromBinary(
    teamCollaboration.ControlHandoffRequestSchema,
    request.mock.calls.find(([path]) => path === controlRoute)![1]!.body as Uint8Array,
  );
  expect(body).toMatchObject({
    action: 'request_review',
    reason: 'Need a second look',
    handoffId: 'handoff-1',
    expectedRevision: 9007199254740993n,
  });
  expect(body.requestId).toMatch(/^[0-9a-f-]{36}$/);
  expect(await screen.findByLabelText('Pending delivery review')).toHaveTextContent('Awaiting a second administrator');
  expect(screen.getByRole('button', { name: 'Approve delivery' })).toBeVisible();
  expect(screen.getByRole('button', { name: 'Cancel' })).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Pause' })).toBeNull();
  expect(screen.queryByRole('button', { name: 'Resume' })).toBeNull();
  expect(screen.queryByRole('button', { name: 'Request review' })).toBeNull();
});

it('lets a different administrator approve delivery from awaiting review', async () => {
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(activityReply({ entries: [entry({ status: 'awaiting_review' })] }))
    .mockResolvedValueOnce(controlReply(entry({ status: 'accepted', revision: 9007199254740994n })))
    .mockResolvedValueOnce(activityReply({ entries: [entry({ status: 'accepted', revision: 9007199254740994n })] }));
  vi.stubGlobal('fetch', request);
  render(page());
  await screen.findByText('handoff-1');
  expect(screen.getByLabelText('Pending delivery review')).toBeVisible();
  expect(screen.getByRole('region', { name: 'Delivery reviews' })).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'Approve delivery' }));
  const dialog = within(await screen.findByRole('dialog'));
  expect(dialog.getByText(/who requested review cannot approve/i)).toBeVisible();
  expect(dialog.getByText(/Release the hold on this delivery/i)).toBeVisible();
  expect(dialog.getByText(/grants no tool permissions/i)).toBeVisible();
  fireEvent.change(dialog.getByLabelText('Reason'), { target: { value: 'Delivery looks safe' } });
  fireEvent.click(dialog.getByRole('button', { name: 'Confirm approve delivery' }));
  await waitFor(() => expect(request.mock.calls.some(([path]) => path === controlRoute)).toBe(true));
  const body = fromBinary(
    teamCollaboration.ControlHandoffRequestSchema,
    request.mock.calls.find(([path]) => path === controlRoute)![1]!.body as Uint8Array,
  );
  expect(body).toMatchObject({
    action: 'approve_delivery',
    reason: 'Delivery looks safe',
    handoffId: 'handoff-1',
  });
  expect(await within(screen.getByRole('list', { name: 'Handoff activity' })).findByText('accepted')).toBeVisible();
  expect(screen.queryByLabelText('Pending delivery review')).toBeNull();
  expect(screen.queryByRole('region', { name: 'Delivery reviews' })).toBeNull();
});

it('surfaces a stale conflict when the same administrator cannot approve delivery', async () => {
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(activityReply({ entries: [entry({ status: 'awaiting_review' })] }))
    .mockResolvedValueOnce(Response.json({ code: 'aborted', message: 'same actor' }, { status: 409 }));
  vi.stubGlobal('fetch', request);
  render(page());
  await screen.findByText('handoff-1');
  fireEvent.click(screen.getByRole('button', { name: 'Approve delivery' }));
  const dialog = within(await screen.findByRole('dialog'));
  fireEvent.change(dialog.getByLabelText('Reason'), { target: { value: 'Self approve' } });
  fireEvent.click(dialog.getByRole('button', { name: 'Confirm approve delivery' }));
  expect(await dialog.findByRole('alert')).toHaveTextContent('Only a different Project administrator can approve');
  expect(dialog.queryByText(/same actor/i)).toBeNull();
});

it('cancels a handoff that is awaiting delivery review', async () => {
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(activityReply({ entries: [entry({ status: 'awaiting_review' })] }))
    .mockResolvedValueOnce(controlReply(entry({ status: 'cancelled', revision: 9007199254740995n })))
    .mockResolvedValueOnce(activityReply({ entries: [] }));
  vi.stubGlobal('fetch', request);
  render(page());
  await screen.findByText('handoff-1');
  fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
  const dialog = within(await screen.findByRole('dialog'));
  fireEvent.change(dialog.getByLabelText('Reason'), { target: { value: 'Stop before delivery' } });
  fireEvent.click(dialog.getByRole('button', { name: 'Confirm cancel' }));
  await waitFor(() => expect(request.mock.calls.some(([path]) => path === controlRoute)).toBe(true));
  const body = fromBinary(
    teamCollaboration.ControlHandoffRequestSchema,
    request.mock.calls.find(([path]) => path === controlRoute)![1]!.body as Uint8Array,
  );
  expect(body).toMatchObject({ action: 'cancel', reason: 'Stop before delivery', handoffId: 'handoff-1' });
});

it.each([
  [403, 'permission_denied', 'do not have access'],
  [401, 'unauthenticated', 'session'],
  [409, 'aborted', 'session'],
] as const)('protects against stale session or access on %s', async (status, code, expected) => {
  const signedOut = vi.fn();
  const denial = Response.json(
    { code, message: 'internal details' },
    { status, headers: status === 409 ? { 'TrogonAI-Session': 'mismatch' } : {} },
  );
  vi.stubGlobal('fetch', vi.fn<typeof fetch>().mockResolvedValueOnce(denial));
  render(page(signedOut));
  if (status === 401 || status === 409) {
    await waitFor(() => expect(signedOut).toHaveBeenCalledOnce());
    expect(screen.queryByRole('list')).toBeNull();
  } else {
    expect(await screen.findByRole('alert')).toHaveTextContent(expected);
    expect(screen.queryByText(/internal details/)).toBeNull();
  }
});

it.each([
  { entries: [entry({ handoffId: '' })] },
  { entries: [entry({ senderAgentId: '' })] },
  { entries: [entry(), entry()] },
  { entries: [entry({ revision: 0n })] },
])('rejects an invalid activity response %o', async (invalid) => {
  vi.stubGlobal('fetch', vi.fn<typeof fetch>().mockResolvedValueOnce(activityReply(invalid)));
  render(page());
  expect(await screen.findByRole('alert')).toHaveTextContent('could not be verified');
  expect(screen.queryByRole('list')).toBeNull();
});

it('refreshes activity independently of the roster form', async () => {
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(activityReply())
    .mockResolvedValueOnce(activityReply({ entries: [] }));
  vi.stubGlobal('fetch', request);
  render(page());
  await screen.findByText('handoff-1');
  fireEvent.click(screen.getByRole('button', { name: 'Refresh activity' }));
  expect(await screen.findByText('No handoff activity for this team.')).toBeVisible();
  expect(request).toHaveBeenCalledTimes(2);
  expect(request.mock.calls.every(([path]) => path === activityRoute)).toBe(true);
});

it('removes activity while a refresh rechecks access', async () => {
  let respond!: (response: Response) => void;
  const pending = new Promise<Response>((resolve) => {
    respond = resolve;
  });
  const request = vi.fn<typeof fetch>().mockResolvedValueOnce(activityReply()).mockReturnValueOnce(pending);
  vi.stubGlobal('fetch', request);
  render(page());
  await screen.findByText('handoff-1');
  fireEvent.click(screen.getByRole('button', { name: 'Refresh activity' }));
  await screen.findByText('Loading handoff activity…');
  expect(screen.queryByText('handoff-1')).toBeNull();
  expect(screen.queryByRole('button', { name: 'Cancel' })).toBeNull();
  respond(Response.json({ code: 'permission_denied' }, { status: 403 }));
  expect(await screen.findByRole('alert')).toHaveTextContent('do not have access');
  expect(screen.queryByRole('region', { name: 'Handoff paths' })).toBeNull();
});

it('clears activity and ends the session immediately on a rejected operator credential', async () => {
  const signedOut = vi.fn();
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(activityReply())
    .mockResolvedValueOnce(new Response(null, { status: 401 }));
  vi.stubGlobal('fetch', request);
  render(page(signedOut));
  fireEvent.click(await screen.findByRole('button', { name: 'Pause' }));
  const dialog = within(await screen.findByRole('dialog'));
  fireEvent.change(dialog.getByLabelText('Reason'), { target: { value: 'Review before running' } });
  fireEvent.click(dialog.getByRole('button', { name: 'Confirm pause' }));
  await waitFor(() => expect(signedOut).toHaveBeenCalledOnce());
  expect(screen.queryByText('handoff-1')).toBeNull();
  expect(request).toHaveBeenCalledTimes(2);
});

it('polls GetActivity while visible and keeps showing the latest handoffs', async () => {
  activityRefresh.intervalMs = pollMs;
  vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(activityReply())
    .mockImplementation(async () =>
      activityReply({ entries: [entry({ status: 'accepted', revision: 9007199254740994n })] }),
    );
  vi.stubGlobal('fetch', request);
  render(page());
  const activity = await screen.findByRole('list', { name: 'Handoff activity' });
  expect(await within(activity).findByText('accepted')).toBeVisible();
  expect(screen.queryByText('queued')).toBeNull();
  expect(request.mock.calls.length).toBeGreaterThanOrEqual(2);
  expect(request.mock.calls.every(([path]) => path === activityRoute)).toBe(true);
});

it('cancels an in-flight poll when the page is hidden and stops polling until visible', async () => {
  activityRefresh.intervalMs = pollMs;
  const visibility = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
  let respond!: (response: Response) => void;
  const pending = new Promise<Response>((resolve) => {
    respond = resolve;
  });
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(activityReply())
    .mockReturnValueOnce(pending)
    .mockImplementation(async () => activityReply({ entries: [entry({ status: 'accepted' })] }));
  vi.stubGlobal('fetch', request);
  render(page());
  await screen.findByText('handoff-1');
  await waitFor(() => expect(request).toHaveBeenCalledTimes(2));
  const signal = request.mock.calls[1][1]?.signal;
  expect(signal).toBeDefined();
  visibility.mockReturnValue('hidden');
  fireEvent(document, new Event('visibilitychange'));
  await waitFor(() => expect(signal!.aborted).toBe(true));
  respond(activityReply({ entries: [entry({ status: 'accepted' })] }));
  await act(() => new Promise((resolve) => setTimeout(resolve, pollMs * 3)));
  expect(request).toHaveBeenCalledTimes(2);
  expect(within(screen.getByRole('list', { name: 'Handoff activity' })).getByText('queued')).toBeVisible();
  visibility.mockReturnValue('visible');
  fireEvent(document, new Event('visibilitychange'));
  await waitFor(() => expect(request.mock.calls.length).toBeGreaterThanOrEqual(3));
});

it('stops polling after unmount', async () => {
  activityRefresh.intervalMs = pollMs;
  vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
  const request = vi.fn<typeof fetch>().mockImplementation(async () => activityReply());
  vi.stubGlobal('fetch', request);
  const view = render(page());
  await screen.findByText('handoff-1');
  view.unmount();
  const callsAtUnmount = request.mock.calls.length;
  await act(() => new Promise((resolve) => setTimeout(resolve, pollMs * 4)));
  expect(request).toHaveBeenCalledTimes(callsAtUnmount);
});

it('does not start overlapping GetActivity polls', async () => {
  activityRefresh.intervalMs = pollMs;
  vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
  let release!: (response: Response) => void;
  const held = new Promise<Response>((resolve) => {
    release = resolve;
  });
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(activityReply())
    .mockReturnValueOnce(held)
    .mockImplementation(async () => activityReply({ entries: [entry({ status: 'paused' })] }));
  vi.stubGlobal('fetch', request);
  render(page());
  await screen.findByText('handoff-1');
  await waitFor(() => expect(request).toHaveBeenCalledTimes(2));
  await act(() => new Promise((resolve) => setTimeout(resolve, pollMs * 3)));
  expect(request).toHaveBeenCalledTimes(2);
  release(activityReply({ entries: [entry({ status: 'paused' })] }));
  expect(await within(screen.getByRole('list', { name: 'Handoff activity' })).findByText('paused')).toBeVisible();
  await waitFor(() => expect(request.mock.calls.length).toBeGreaterThanOrEqual(3));
});

it('clears handoff metadata immediately when a poll is unauthorized', async () => {
  activityRefresh.intervalMs = pollMs;
  vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(activityReply())
    .mockResolvedValueOnce(Response.json({ code: 'permission_denied' }, { status: 403 }));
  vi.stubGlobal('fetch', request);
  render(page());
  await screen.findByText('handoff-1');
  expect(await screen.findByRole('alert')).toHaveTextContent('do not have access');
  expect(screen.queryByRole('region', { name: 'Handoff paths' })).toBeNull();
  expect(screen.queryByText('handoff-1')).toBeNull();
  expect(screen.queryByRole('button', { name: 'Cancel' })).toBeNull();
  await act(() => new Promise((resolve) => setTimeout(resolve, pollMs * 3)));
  expect(request).toHaveBeenCalledTimes(2);
});

it('clears the activity cache on poll denial and requires an explicit refresh', async () => {
  activityRefresh.intervalMs = pollMs;
  vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
  const queries = new QueryClient();
  const key = ['handoff-activity', 'current', projectId, teamId];
  queries.setQueryData([...key, 'older'], { entries: [entry()] });
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(activityReply())
    .mockResolvedValueOnce(Response.json({ code: 'permission_denied' }, { status: 403 }))
    .mockImplementation(async () => activityReply({ entries: [entry({ handoffId: 'handoff-new' })] }));
  vi.stubGlobal('fetch', request);
  render(page(undefined, undefined, queries));
  await screen.findByText('handoff-1');
  expect(await screen.findByRole('alert')).toHaveTextContent('do not have access');
  expect(screen.queryByText('handoff-1')).toBeNull();
  expect(queries.getQueryData(key)).toBeUndefined();
  expect(queries.getQueryData([...key, 'older'])).toBeUndefined();
  await act(async () => {
    window.dispatchEvent(new Event('offline'));
    window.dispatchEvent(new Event('online'));
    await queries.invalidateQueries({ queryKey: key });
  });
  expect(request).toHaveBeenCalledTimes(2);
  expect(screen.getByRole('alert')).toHaveTextContent('do not have access');
  fireEvent.click(screen.getByRole('button', { name: 'Refresh activity' }));
  await screen.findByText('handoff-new');
  expect(screen.queryByText('handoff-1')).toBeNull();
});

it('keeps the control reason and retry id stable across a poll', async () => {
  activityRefresh.intervalMs = pollMs;
  vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
  let controls = 0;
  let reads = 0;
  const request = vi.fn<typeof fetch>().mockImplementation(async (path) => {
    if (path === controlRoute) {
      controls++;
      if (controls === 1) return Response.json({ code: 'unavailable' }, { status: 503 });
      return controlReply();
    }
    reads++;
    return reads === 1 ? activityReply() : activityReply({ entries: [entry({ revision: 9007199254740994n })] });
  });
  vi.stubGlobal('fetch', request);
  render(page());
  await screen.findByText('handoff-1');
  fireEvent.click(screen.getByRole('button', { name: 'Pause' }));
  const dialog = within(await screen.findByRole('dialog'));
  fireEvent.change(dialog.getByLabelText('Reason'), { target: { value: 'Hold for review' } });
  expect(dialog.getByText(/9007199254740993/)).toBeVisible();
  await waitFor(() => expect(reads).toBeGreaterThanOrEqual(2));
  expect(dialog.getByLabelText('Reason')).toHaveValue('Hold for review');
  expect(dialog.getByText(/9007199254740993/)).toBeVisible();
  fireEvent.click(dialog.getByRole('button', { name: 'Confirm pause' }));
  expect(await dialog.findByRole('alert')).toHaveTextContent('unavailable');
  fireEvent.click(dialog.getByRole('button', { name: 'Confirm pause' }));
  await waitFor(() => expect(request.mock.calls.filter(([path]) => path === controlRoute)).toHaveLength(2));
  const bodies = request.mock.calls
    .filter(([path]) => path === controlRoute)
    .map(([, init]) => fromBinary(teamCollaboration.ControlHandoffRequestSchema, init!.body as Uint8Array));
  expect(bodies[0].reason).toBe('Hold for review');
  expect(bodies[0].expectedRevision).toBe(9007199254740993n);
  expect(bodies[1].requestId).toBe(bodies[0].requestId);
  expect(bodies[1].expectedRevision).toBe(9007199254740993n);
});

it('ignores a late response from a previous team after the selection changes', async () => {
  let respond!: (response: Response) => void;
  const pending = new Promise<Response>((resolve) => {
    respond = resolve;
  });
  const request = vi
    .fn<typeof fetch>()
    .mockReturnValueOnce(pending)
    .mockResolvedValueOnce(activityReply({ entries: [entry({ handoffId: 'handoff-b' })] }));
  vi.stubGlobal('fetch', request);
  const client = new QueryClient();
  const view = render(
    <QueryClientProvider client={client}>
      <HandoffActivityPanel project={projectId} teamId="team-a" tag="current" onUnauthenticated={vi.fn()} />
    </QueryClientProvider>,
  );
  expect(await screen.findByText('Loading handoff activity…')).toBeVisible();
  view.rerender(
    <QueryClientProvider client={client}>
      <HandoffActivityPanel project={projectId} teamId="team-b" tag="current" onUnauthenticated={vi.fn()} />
    </QueryClientProvider>,
  );
  expect(await screen.findByText('handoff-b')).toBeVisible();
  respond(activityReply({ entries: [entry({ handoffId: 'handoff-a' })] }));
  await act(() => Promise.resolve());
  expect(screen.queryByText('handoff-a')).toBeNull();
  expect(screen.getByText('handoff-b')).toBeVisible();
});

it('hides activity immediately when control access is revoked', async () => {
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(activityReply())
    .mockResolvedValueOnce(Response.json({ code: 'permission_denied' }, { status: 403 }));
  vi.stubGlobal('fetch', request);
  render(page());
  fireEvent.click(await screen.findByRole('button', { name: 'Pause' }));
  const dialog = within(await screen.findByRole('dialog'));
  fireEvent.change(dialog.getByLabelText('Reason'), { target: { value: 'Review' } });
  fireEvent.click(dialog.getByRole('button', { name: 'Confirm pause' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('do not have access');
  expect(screen.queryByRole('region', { name: 'Handoff paths' })).toBeNull();
  expect(screen.queryByText('handoff-1')).toBeNull();
  expect(screen.queryByRole('dialog')).toBeNull();
});

it('does not retain unverified activity after a service outage', async () => {
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(activityReply())
    .mockResolvedValueOnce(Response.json({ code: 'unavailable' }, { status: 503 }));
  vi.stubGlobal('fetch', request);
  render(page());
  await screen.findByText('handoff-1');
  fireEvent.click(screen.getByRole('button', { name: 'Refresh activity' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('unavailable');
  expect(screen.queryByText('handoff-1')).toBeNull();
});

it('shows work and job controls only while the signed host allows them', async () => {
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(activityReply({ canManageWork: true }))
    .mockResolvedValueOnce(activityReply());
  vi.stubGlobal('fetch', request);
  render(page());
  expect(await screen.findByText('Work offers')).toBeVisible();
  expect(screen.getByText('Job progress')).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'Refresh activity' }));
  await screen.findByText('handoff-1');
  expect(screen.queryByText('Work offers')).toBeNull();
  expect(screen.queryByText('Job progress')).toBeNull();
});

it('shows review choice only while the signed host enables session input', async () => {
  const entries = [preparedInputEntry()];
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(activityReply({ entries, sessionInputEnabled: true }))
    .mockResolvedValueOnce(activityReply({ entries }))
    .mockResolvedValueOnce(activityReply({ entries, sessionInputEnabled: true }));
  vi.stubGlobal('fetch', request);
  render(page());
  expect(await screen.findByText('Review choice')).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'Refresh activity' }));
  await waitFor(() => expect(screen.queryByText('Review choice')).toBeNull());
  fireEvent.click(screen.getByRole('button', { name: 'Refresh activity' }));
  expect(await screen.findByText('Review choice')).toBeVisible();
});

it('shows tool permission for controllers separately from delivery review and review choice', async () => {
  const entries = [preparedInputEntry()];
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(activityReply({ entries, canControl: true, sessionToolPermissionsEnabled: true }))
    .mockResolvedValueOnce(activityReply({ entries, canControl: true, sessionToolPermissionsEnabled: false }))
    .mockResolvedValueOnce(
      activityReply({ entries, canControl: true, sessionToolPermissionsEnabled: true, sessionInputEnabled: true }),
    );
  vi.stubGlobal('fetch', request);
  render(page());
  expect(await screen.findByText('Tool permission')).toBeVisible();
  expect(screen.queryByText('Review choice')).toBeNull();
  expect(screen.getByLabelText('Handoff ID')).toBeVisible();
  expect(screen.getByLabelText('Operation ID')).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'Refresh activity' }));
  await waitFor(() => expect(screen.queryByText('Tool permission')).toBeNull());
  fireEvent.click(screen.getByRole('button', { name: 'Refresh activity' }));
  expect(await screen.findByText('Tool permission')).toBeVisible();
  expect(await screen.findByText('Review choice')).toBeVisible();
});

it('keeps a loaded review choice through a brief activity refresh', async () => {
  const entries = [preparedInputEntry()];
  let finishRefresh!: (value: Response) => void;
  const request = vi.fn<typeof fetch>(async (input) => {
    const url = String(input);
    if (url === sessionInputRoute) return sessionInputReply();
    if (url !== activityRoute) throw new Error(`unexpected ${url}`);
    if (request.mock.calls.filter(([value]) => String(value) === activityRoute).length === 1) {
      return activityReply({ entries, sessionInputEnabled: true });
    }
    return new Promise<Response>((resolve) => {
      finishRefresh = resolve;
    });
  });
  vi.stubGlobal('fetch', request);
  render(page());
  expect(await screen.findByText('Review choice')).toBeVisible();
  fireEvent.change(screen.getByLabelText('Eligible handoff'), { target: { value: 'handoff-prepared' } });
  fireEvent.click(screen.getByRole('button', { name: 'Load review choice' }));
  expect(await screen.findByText(sessionInputQuestion)).toBeVisible();
  expect(screen.getByText('req-1')).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'Refresh activity' }));
  expect(await screen.findByText('Loading handoff activity…')).toBeVisible();
  expect(screen.getByText('req-1')).not.toBeVisible();
  expect(screen.getByText('Security')).toBeDisabled();
  await act(async () => {
    finishRefresh(activityReply({ entries, sessionInputEnabled: true }));
  });
  expect(await screen.findByRole('list', { name: 'Handoff activity' })).toBeVisible();
  expect(screen.getByText('req-1')).toBeVisible();
  expect(screen.getByText(sessionInputQuestion)).toBeVisible();
  expect(screen.getByRole('button', { name: 'Security' })).toBeEnabled();
  expect(request.mock.calls.filter(([value]) => String(value) === sessionInputRoute)).toHaveLength(1);
});

it('clears a loaded review choice once a committed reply lands after refresh', async () => {
  const original = preparedInputEntry();
  const reply = entry({
    handoffId: 'handoff-reply',
    replyTo: original.handoffId,
    senderAgentId: original.recipientAgentId,
    recipientAgentId: original.senderAgentId,
    status: 'queued',
  });
  const request = vi.fn<typeof fetch>(async (input) => {
    const url = String(input);
    if (url === sessionInputRoute) return sessionInputReply();
    if (url !== activityRoute) throw new Error(`unexpected ${url}`);
    if (request.mock.calls.filter(([value]) => String(value) === activityRoute).length === 1) {
      return activityReply({ entries: [original], sessionInputEnabled: true });
    }
    return activityReply({ entries: [original, reply], sessionInputEnabled: true });
  });
  vi.stubGlobal('fetch', request);
  render(page());
  fireEvent.change(await screen.findByLabelText('Eligible handoff'), {
    target: { value: 'handoff-prepared' },
  });
  fireEvent.click(screen.getByRole('button', { name: 'Load review choice' }));
  expect(await screen.findByText('req-1')).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'Refresh activity' }));
  await waitFor(() => expect(screen.queryByText('Review choice')).toBeNull());
  expect(screen.queryByText('req-1')).toBeNull();
  expect(screen.queryByText(sessionInputQuestion)).toBeNull();
});

it('shows role grant administration only while the signed host allows work and role management', async () => {
  const agents = [presenceAgent()];
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(activityReply({ canManageWork: true, canManageRoles: true, agents }))
    .mockResolvedValueOnce(activityReply({ canManageWork: true, agents }))
    .mockResolvedValueOnce(activityReply({ canManageRoles: true, agents }))
    .mockResolvedValueOnce(activityReply({ canManageWork: true, canManageRoles: true, agents }));
  vi.stubGlobal('fetch', request);
  render(page());
  expect(await screen.findByText('Role grants')).toBeVisible();
  expect(screen.queryByText('Operator delegation')).toBeNull();
  expect(screen.getByRole('button', { name: 'Load current grant' })).toBeVisible();
  expect(screen.getByRole('option', { name: /agent:remy · revision 9007199254740993/ })).toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: 'Refresh activity' }));
  await waitFor(() => expect(screen.queryByText('Role grants')).toBeNull());
  expect(screen.getByText('Work offers')).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'Refresh activity' }));
  await waitFor(() => expect(screen.queryByText('Work offers')).toBeNull());
  expect(screen.queryByText('Role grants')).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'Refresh activity' }));
  expect(await screen.findByText('Role grants')).toBeVisible();
  expect(screen.queryByText('Operator delegation')).toBeNull();
  expect(screen.getByText('Work offers')).toBeVisible();
});

it('shows operator delegation only while work, role, and delegation management are allowed', async () => {
  const agents = [presenceAgent()];
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(
      activityReply({ canManageWork: true, canManageRoles: true, canManageDelegations: true, agents }),
    )
    .mockResolvedValueOnce(activityReply({ canManageWork: true, canManageRoles: true, agents }))
    .mockResolvedValueOnce(
      activityReply({ canManageWork: true, canManageRoles: true, canManageDelegations: true, agents }),
    );
  vi.stubGlobal('fetch', request);
  render(page());
  expect(await screen.findByText('Operator delegation')).toBeVisible();
  expect(screen.getByText('Role grants')).toBeVisible();
  expect(screen.getByRole('button', { name: 'Load delegation' })).toBeVisible();
  expect(
    within(screen.getByRole('combobox', { name: 'Delegation target' })).getByRole('option', {
      name: /agent:remy · Agent revision 9007199254740993/,
    }),
  ).toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: 'Refresh activity' }));
  await waitFor(() => expect(screen.queryByText('Operator delegation')).toBeNull());
  expect(screen.getByText('Role grants')).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'Refresh activity' }));
  expect(await screen.findByText('Operator delegation')).toBeVisible();
  expect(screen.getByText('Role grants')).toBeVisible();
});

it('hides a mounted operator delegation panel when delegation management is withdrawn', async () => {
  const agents = [presenceAgent()];
  let allowDelegations = true;
  const request = vi.fn<typeof fetch>(async () =>
    activityReply({
      canManageWork: true,
      canManageRoles: true,
      canManageDelegations: allowDelegations,
      agents,
    }),
  );
  vi.stubGlobal('fetch', request);
  render(page());
  expect(await screen.findByText('Operator delegation')).toBeVisible();
  fireEvent.change(screen.getByLabelText('Delegation target'), {
    target: { value: JSON.stringify(['agent:remy', agentRevision.toString()]) },
  });
  expect(screen.getByLabelText('Delegation target')).toHaveValue(
    JSON.stringify(['agent:remy', agentRevision.toString()]),
  );
  allowDelegations = false;
  fireEvent.click(screen.getByRole('button', { name: 'Refresh activity' }));
  await waitFor(() => expect(screen.queryByText('Operator delegation')).toBeNull());
  expect(screen.getByText('Role grants')).toBeVisible();
});

it('inspects one listed revision on demand and clears the roster grant when Work access ends', async () => {
  const agents: AgentPresence[] = [
    presenceAgent(),
    { ...presenceAgent({ agentId: 'agent:sage' }), condition: 'input' },
  ];
  let canManageWork = true;
  const request = vi.fn<typeof fetch>(async (input) => {
    if (String(input) === roleGrantRoute) return roleGrantReply();
    return activityReply({ canManageWork, canManageRoles: true, agents });
  });
  vi.stubGlobal('fetch', request);
  render(page(vi.fn(), ['agent:remy']));
  const roster = await screen.findByRole('list', { name: 'Agent presence' });
  const reads = () => request.mock.calls.filter(([path]) => String(path) === roleGrantRoute);
  expect(within(roster).queryByText('agent:sage')).toBeNull();
  expect(screen.queryByRole('heading', { name: 'Waiting for a person' })).toBeNull();
  expect(reads()).toHaveLength(0);
  fireEvent.click(within(roster).getByRole('button', { name: 'Inspect grant' }));
  expect(await within(roster).findByText(/verify/)).toBeVisible();
  expect(within(roster).getByText(/reviewer/)).toBeVisible();
  expect(reads()).toHaveLength(1);
  const body = fromBinary(teamRole.GetRoleGrantRequestSchema, reads()[0][1]!.body as Uint8Array);
  expect(body).toMatchObject({
    projectId: { value: projectId },
    teamId: { value: teamId },
    agentId: { value: 'agent:remy' },
    agentRevision,
  });
  expect(screen.queryByRole('region', { name: 'Current role grant' })).toBeNull();
  canManageWork = false;
  fireEvent.click(screen.getByRole('button', { name: 'Refresh activity' }));
  await waitFor(() => expect(screen.queryByText('Role grants')).toBeNull());
  const refreshed = await screen.findByRole('list', { name: 'Agent presence' });
  expect(within(refreshed).queryByRole('button', { name: /grant/i })).toBeNull();
  expect(within(refreshed).queryByText(/verify/)).toBeNull();
});

it('clears the presence detail when the administrator revokes the displayed grant', async () => {
  const agents = [presenceAgent()];
  const request = vi.fn<typeof fetch>(async (input) => {
    if (String(input) === roleGrantRoute) return roleGrantReply();
    if (String(input).endsWith('/RevokeRoleGrant')) {
      const schema = teamRole.RevokeRoleGrantResponseSchema;
      return new Response(Uint8Array.from(toBinary(schema, create(schema, { revision: grantRevision }))), {
        headers: { 'content-type': 'application/proto' },
      });
    }
    return activityReply({ canManageWork: true, canManageRoles: true, agents });
  });
  vi.stubGlobal('fetch', request);
  render(page());
  fireEvent.click(await screen.findByRole('button', { name: 'Inspect grant' }));
  const presence = () => within(screen.getByRole('list', { name: 'Agent presence' }));
  expect(await presence().findByText(/verify/)).toBeVisible();
  fireEvent.change(screen.getByLabelText('Agent revision'), {
    target: { value: JSON.stringify(['agent:remy', agentRevision.toString()]) },
  });
  fireEvent.click(screen.getByRole('button', { name: 'Load current grant' }));
  fireEvent.click(await screen.findByRole('button', { name: 'Revoke grant' }));
  fireEvent.click(await screen.findByRole('button', { name: 'Confirm revoke' }));
  expect(await screen.findByText(/Revoked grant revision/)).toBeVisible();
  expect(presence().queryByText(/verify/)).toBeNull();
  expect(presence().getByRole('button', { name: 'Inspect grant' })).toHaveAttribute('aria-expanded', 'false');
});

it('clears a loaded role grant when role administration access is revoked', async () => {
  const agents = [presenceAgent()];
  let activityLoads = 0;
  const request = vi.fn<typeof fetch>(async (input) => {
    const path = String(input);
    if (path === roleGrantRoute) return roleGrantReply();
    activityLoads += 1;
    if (activityLoads === 1) {
      return activityReply({ canManageWork: true, canManageRoles: true, agents });
    }
    return activityReply({ canManageWork: true, agents });
  });
  vi.stubGlobal('fetch', request);
  render(page());
  expect(await screen.findByText('Role grants')).toBeVisible();
  fireEvent.change(screen.getByLabelText('Agent revision'), {
    target: { value: JSON.stringify(['agent:remy', agentRevision.toString()]) },
  });
  fireEvent.click(screen.getByRole('button', { name: 'Load current grant' }));
  expect(await screen.findByRole('region', { name: 'Current role grant' })).toBeVisible();
  expect(screen.getByText('Current grant')).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'Refresh activity' }));
  await waitFor(() => expect(screen.queryByText('Role grants')).toBeNull());
  expect(screen.queryByRole('region', { name: 'Current role grant' })).toBeNull();
  expect(screen.queryByText('Current grant')).toBeNull();
  expect(screen.getByText('Work offers')).toBeVisible();
});

it('clears a loaded role grant when the selected team changes', async () => {
  const agents = [presenceAgent()];
  const request = vi.fn<typeof fetch>(async (input) => {
    const path = String(input);
    if (path === roleGrantRoute) return roleGrantReply();
    return activityReply({ canManageWork: true, canManageRoles: true, agents });
  });
  vi.stubGlobal('fetch', request);
  const client = new QueryClient();
  const view = render(
    <QueryClientProvider client={client}>
      <HandoffActivityPanel project={projectId} teamId="team-a" tag="current" onUnauthenticated={vi.fn()} />
    </QueryClientProvider>,
  );
  expect(await screen.findByText('Role grants')).toBeVisible();
  fireEvent.change(screen.getByLabelText('Agent revision'), {
    target: { value: JSON.stringify(['agent:remy', agentRevision.toString()]) },
  });
  fireEvent.click(screen.getByRole('button', { name: 'Load current grant' }));
  expect(await screen.findByRole('region', { name: 'Current role grant' })).toBeVisible();
  view.rerender(
    <QueryClientProvider client={client}>
      <HandoffActivityPanel project={projectId} teamId="team-b" tag="current" onUnauthenticated={vi.fn()} />
    </QueryClientProvider>,
  );
  expect(await screen.findByText('Role grants')).toBeVisible();
  await waitFor(() => expect(screen.queryByRole('region', { name: 'Current role grant' })).toBeNull());
  expect(screen.getByLabelText('Agent revision')).toHaveValue('');
  expect(screen.getByRole('button', { name: 'Load current grant' })).toBeDisabled();
});

it('shows the verified automatic task only with Work access and both participants on the roster', async () => {
  const row = {
    ...entry({ replyTo: '', status: 'acknowledged' }),
    requestedWork: { roleId: 'reviewer', budget: 3n, requiredCapabilities: ['verify'] },
    automaticTaskId: '0123456789abcdef0123456789abcdef',
  };
  const removed = {
    ...row,
    handoffId: 'other-request',
    recipientAgentId: 'removed',
    automaticTaskId: 'f'.repeat(32),
  };
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(activityReply({ canControl: false, canManageWork: true, entries: [row, removed] }))
    .mockResolvedValueOnce(activityReply({ canControl: false, canManageWork: false, entries: [row] }));
  vi.stubGlobal('fetch', request);
  render(page(vi.fn(), ['agent:quinn', 'agent:remy']));
  const list = await screen.findByRole('list', { name: 'Handoff activity' });
  expect(within(list).getByText(row.automaticTaskId)).toBeVisible();
  expect(within(list).getByText(row.handoffId)).toBeVisible();
  expect(screen.queryByText(removed.handoffId)).toBeNull();
  expect(screen.queryByText(removed.automaticTaskId)).toBeNull();
  expect(request).toHaveBeenCalledTimes(1);
  fireEvent.click(screen.getByRole('button', { name: 'Refresh activity' }));
  await screen.findByRole('list', { name: 'Handoff activity' });
  expect(screen.queryByText(row.automaticTaskId)).toBeNull();
  expect(screen.queryByText('Work offers')).toBeNull();
});

it('lets an authorized operator choose a pending private request as the work correlation id', async () => {
  vi.stubGlobal(
    'fetch',
    vi.fn<typeof fetch>().mockResolvedValueOnce(
      activityReply({
        canManageWork: true,
        entries: [
          entry({ handoffId: 'msg-removed-9', recipientAgentId: 'agent:removed', replyTo: '', status: 'queued' }),
          entry({ handoffId: 'msg-private-9', replyTo: '', status: 'accepted' }),
          entry({ handoffId: 'msg-reply-9', replyTo: 'msg-private-9', status: 'queued' }),
          entry({ handoffId: 'msg-cancelled-9', replyTo: '', status: 'cancelled' }),
        ],
      }),
    ),
  );
  render(page(vi.fn(), ['agent:quinn', 'agent:remy']));
  expect(await screen.findByText('Work offers')).toBeVisible();
  const picker = screen.getByRole('combobox', { name: 'Pending private request' });
  expect(
    within(picker).getByRole('option', { name: /agent:quinn → agent:remy · accepted · msg-private-9/ }),
  ).toBeVisible();
  expect(within(picker).queryByRole('option', { name: /msg-removed-9/ })).toBeNull();
  expect(within(picker).queryByRole('option', { name: /msg-reply-9/ })).toBeNull();
  expect(within(picker).queryByRole('option', { name: /msg-cancelled-9/ })).toBeNull();
  fireEvent.change(picker, { target: { value: 'msg-private-9' } });
  expect(screen.getByLabelText('Correlation ID')).toHaveValue('msg-private-9');
  expect(screen.queryByText(/private body|sealed|ciphertext/i)).toBeNull();
});

const automaticTaskId = 'c'.repeat(32);

function workReply(taskId: string) {
  const body = toBinary(
    teamWork.GetWorkResponseSchema,
    create(teamWork.GetWorkResponseSchema, {
      work: {
        taskId,
        revision: 3n,
        status: 'offered',
        offerId: 'offer-auto',
        roleId: 'reviewer',
        correlationId: 'msg-automatic',
        evidenceRef: 'ev-auto',
        offerBudget: 10n,
        privateRecipientAgentId: 'agent:remy',
      },
    }),
  );
  return new Response(Uint8Array.from(body), { headers: { 'content-type': 'application/proto' } });
}

it('shows a verified automatic task id and inspects it from signed activity', async () => {
  const item = {
    ...entry({ handoffId: 'msg-automatic', replyTo: '', status: 'queued' }),
    automaticTaskId,
    requestedWork: { roleId: 'reviewer', budget: 10n, requiredCapabilities: [] },
  };
  const request = vi.fn<typeof fetch>().mockImplementation(async (input) => {
    const url = String(input);
    if (url.endsWith('/GetActivity')) {
      return activityReply({
        canManageWork: true,
        canControl: false,
        entries: [item, entry({ handoffId: 'msg-manual', replyTo: '', status: 'accepted' })],
      });
    }
    if (url.endsWith('/GetWork')) return workReply(automaticTaskId);
    return Response.json({ code: 'unimplemented' }, { status: 501 });
  });
  vi.stubGlobal('fetch', request);
  render(page(vi.fn(), ['agent:quinn', 'agent:remy']));
  const activity = await screen.findByRole('list', { name: 'Handoff activity' });
  expect(within(activity).getByLabelText('Automatic task ID')).toHaveTextContent(automaticTaskId);
  const picker = screen.getByRole('combobox', { name: 'Pending private request' });
  expect(within(picker).queryByRole('option', { name: /msg-automatic/ })).toBeNull();
  expect(within(picker).getByRole('option', { name: /msg-manual/ })).toBeVisible();
  fireEvent.change(screen.getByLabelText('Task ID'), { target: { value: 'draft' } });
  fireEvent.click(within(activity).getByRole('button', { name: 'Inspect work' }));
  expect(await screen.findByRole('textbox', { name: 'Task ID' })).toHaveValue(automaticTaskId);
  expect(await screen.findByText('offer-auto')).toBeVisible();
  expect(screen.getByRole('button', { name: 'Cancel work' })).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Offer work' })).toBeNull();
  expect(request.mock.calls.some(([url]) => String(url).endsWith('/GetWork'))).toBe(true);
  expect(screen.queryByText(/private body|sealed|ciphertext/i)).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'Back to work offers' }));
  expect(screen.getByLabelText('Task ID')).toHaveValue('draft');
});

it('refuses a task that belongs to a different handoff', async () => {
  const item = {
    ...entry({ handoffId: 'other', replyTo: '' }),
    automaticTaskId,
    requestedWork: { roleId: 'reviewer', budget: 10n, requiredCapabilities: [] },
  };
  vi.stubGlobal(
    'fetch',
    vi
      .fn<typeof fetch>()
      .mockResolvedValueOnce(activityReply({ canManageWork: true, canControl: false, entries: [item] }))
      .mockResolvedValueOnce(workReply(automaticTaskId)),
  );
  render(page());
  fireEvent.click(await screen.findByRole('button', { name: 'Inspect work' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('could not be verified');
  expect(screen.queryByRole('button', { name: 'Cancel work' })).toBeNull();
  expect(screen.queryByText('offer-auto')).toBeNull();
});

it('hides automatic task inspection when work management access is lost', async () => {
  const item = {
    ...entry({ handoffId: 'msg-automatic', replyTo: '', status: 'queued' }),
    automaticTaskId,
    requestedWork: { roleId: 'reviewer', budget: 10n, requiredCapabilities: [] },
  };
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(activityReply({ canManageWork: true, canControl: false, entries: [item] }))
    .mockResolvedValueOnce(Response.json({ code: 'permission_denied' }, { status: 403 }));
  vi.stubGlobal('fetch', request);
  render(page(vi.fn(), ['agent:quinn', 'agent:remy']));
  const activity = await screen.findByRole('list', { name: 'Handoff activity' });
  expect(within(activity).getByLabelText('Automatic task ID')).toHaveTextContent(automaticTaskId);
  expect(within(activity).getByRole('button', { name: 'Inspect work' })).toBeVisible();
  expect(screen.getByText('Work offers')).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'Refresh activity' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('do not have access');
  expect(screen.queryByLabelText('Automatic task ID')).toBeNull();
  expect(screen.queryByRole('button', { name: 'Inspect work' })).toBeNull();
  expect(screen.queryByText('Work offers')).toBeNull();
});

function decision(overrides: Partial<HandoffDecision> = {}): HandoffDecision {
  return {
    revision: 9007199254740993n,
    action: 'pause',
    actorId: 'person:ada',
    reason: 'Hold for review',
    timestampMs: 1_700_000_000_100n,
    ...overrides,
  };
}

function historyPage(overrides: Partial<HandoffHistory> = {}): HandoffHistory {
  return {
    decisions: [decision()],
    nextBeforeRevision: 0n,
    ...overrides,
  };
}

function mockActivity(partial: Partial<ActivityClient> = {}): ActivityClient {
  const item = entry();
  return {
    getActivity: vi.fn(async () => ({ agents: [], entries: [item], canControl: true, canManageWork: false })),
    controlHandoff: vi.fn(async () => item),
    getHandoffHistory: vi.fn(async () => historyPage()),
    ...partial,
  };
}

function panel({
  client,
  project = projectId,
  team = teamId,
  tag = 'current',
  memberIds,
  queries = new QueryClient(),
  onUnauthenticated = vi.fn(),
}: {
  client: ActivityClient;
  project?: string;
  team?: string;
  tag?: string;
  memberIds?: readonly string[];
  queries?: QueryClient;
  onUnauthenticated?: () => void;
}) {
  return (
    <QueryClientProvider client={queries}>
      <HandoffActivityPanel
        project={project}
        teamId={team}
        tag={tag}
        memberIds={memberIds}
        onUnauthenticated={onUnauthenticated}
        client={client}
      />
    </QueryClientProvider>
  );
}

const automaticWorkLabels = {
  offered: 'Work offered',
  claimed: 'Work claimed',
  lease_expired: 'Work lease expired',
  completed: 'Work completed',
  cancelled: 'Work cancelled',
  retries_exhausted: 'Work retries exhausted',
  delivery_failed: 'Work delivery failed',
} as const satisfies Record<AutomaticWorkStatus, string>;

function automaticEntry(overrides: Partial<HandoffEntry> = {}): HandoffEntry {
  return {
    ...entry({ handoffId: 'msg-automatic', replyTo: '', status: 'queued' }),
    automaticTaskId,
    requestedWork: { roleId: 'reviewer', budget: 10n, requiredCapabilities: [] },
    ...overrides,
  };
}

it.each(Object.entries(automaticWorkLabels) as [AutomaticWorkStatus, string][])(
  'shows verified automatic work status %s separately from delivery',
  async (status, label) => {
    const client = mockActivity({
      getActivity: vi.fn(async () => ({
        agents: [],
        canControl: false,
        canManageWork: true,
        entries: [automaticEntry({ status: 'accepted', automaticWorkStatus: status })],
      })),
    });
    render(panel({ client }));
    const activity = await screen.findByRole('list', { name: 'Handoff activity' });
    expect(within(activity).getByText('accepted')).toBeVisible();
    expect(within(activity).getByLabelText('Automatic work status')).toHaveTextContent(label);
    expect(within(activity).getByLabelText('Automatic task ID')).toHaveTextContent(automaticTaskId);
    expect(within(activity).getByRole('button', { name: 'Inspect work' })).toBeVisible();
    expect(within(activity).queryByText(new RegExp(`^${status}$`))).toBeNull();
  },
);

it('keeps a verified automatic task without inventing work status from delivery', async () => {
  const client = mockActivity({
    getActivity: vi.fn(async () => ({
      agents: [],
      canControl: false,
      canManageWork: true,
      entries: [automaticEntry({ status: 'accepted' })],
    })),
  });
  render(panel({ client }));
  const activity = await screen.findByRole('list', { name: 'Handoff activity' });
  expect(within(activity).getByText('accepted')).toBeVisible();
  expect(within(activity).getByLabelText('Automatic task ID')).toHaveTextContent(automaticTaskId);
  expect(within(activity).getByRole('button', { name: 'Inspect work' })).toBeVisible();
  expect(within(activity).queryByLabelText('Automatic work status')).toBeNull();
  for (const label of Object.values(automaticWorkLabels)) {
    expect(within(activity).queryByText(label)).toBeNull();
  }
});

it('hides automatic work status and task link without work management authority', async () => {
  const client = mockActivity({
    getActivity: vi.fn(async () => ({
      agents: [],
      canControl: false,
      canManageWork: false,
      entries: [automaticEntry({ automaticWorkStatus: 'claimed' })],
    })),
  });
  render(panel({ client }));
  const activity = await screen.findByRole('list', { name: 'Handoff activity' });
  expect(within(activity).getByText('queued')).toBeVisible();
  expect(within(activity).queryByLabelText('Automatic work status')).toBeNull();
  expect(within(activity).queryByLabelText('Automatic task ID')).toBeNull();
  expect(within(activity).queryByRole('button', { name: 'Inspect work' })).toBeNull();
  expect(screen.queryByText('Work claimed')).toBeNull();
});

it('shows verified automatic turn usage for a non-Work administrator', async () => {
  const row: HandoffEntry = {
    ...entry({ replyTo: 'msg-9' }),
    reservedTurns: 1,
    turnLimit: 3,
  };
  const client = mockActivity({
    getActivity: vi.fn(async () => ({
      agents: [],
      canControl: false,
      canManageWork: false,
      entries: [row],
    })),
  });
  render(panel({ client }));
  const activity = await screen.findByRole('list', { name: 'Handoff activity' });
  const count = within(activity).getByLabelText('Automatic turns reserved');
  expect(count).toHaveTextContent('1 of 3');
  expect(within(activity).queryByLabelText('Automatic work status')).toBeNull();
  expect(within(activity).queryByLabelText('Automatic task ID')).toBeNull();
  expect(within(activity).queryByRole('button', { name: 'Inspect work' })).toBeNull();
  const stamp = within(activity).getByText('2023-11-14T22:13:20.000Z');
  expect(count.compareDocumentPosition(stamp) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
});

it('shows explicit zero reserved turns on a reply without inventing a count', async () => {
  const row: HandoffEntry = {
    ...entry({ handoffId: 'reply-1', replyTo: 'msg-9', status: 'queued' }),
    reservedTurns: 0,
    turnLimit: 3,
  };
  const client = mockActivity({
    getActivity: vi.fn(async () => ({
      agents: [],
      canControl: true,
      canManageWork: false,
      entries: [row],
    })),
  });
  render(panel({ client }));
  const activity = await screen.findByRole('list', { name: 'Handoff activity' });
  expect(within(activity).getByLabelText('Automatic turns reserved')).toHaveTextContent('0 of 3');
  expect(within(activity).queryByText(/of 3/)).toBeVisible();
});

it('does not invent automatic turn usage when the host omitted the pair', async () => {
  const client = mockActivity({
    getActivity: vi.fn(async () => ({
      agents: [],
      canControl: false,
      canManageWork: false,
      entries: [entry()],
    })),
  });
  render(panel({ client }));
  const activity = await screen.findByRole('list', { name: 'Handoff activity' });
  expect(within(activity).queryByLabelText('Automatic turns reserved')).toBeNull();
  expect(within(activity).queryByText(/\d+ of \d+/)).toBeNull();
});

it('refreshes automatic work status and drops it when work authority is lost', async () => {
  let workStatus: AutomaticWorkStatus = 'claimed';
  let canManageWork = true;
  const client = mockActivity({
    getActivity: vi.fn(async () => ({
      agents: [],
      canControl: false,
      canManageWork,
      entries: [automaticEntry({ automaticWorkStatus: workStatus })],
    })),
  });
  render(panel({ client }));
  expect(await screen.findByLabelText('Automatic work status')).toHaveTextContent('Work claimed');
  expect(screen.getByRole('button', { name: 'Inspect work' })).toBeVisible();
  workStatus = 'lease_expired';
  fireEvent.click(screen.getByRole('button', { name: 'Refresh activity' }));
  await waitFor(() => expect(screen.getByLabelText('Automatic work status')).toHaveTextContent('Work lease expired'));
  expect(screen.getByRole('button', { name: 'Inspect work' })).toBeVisible();
  canManageWork = false;
  fireEvent.click(screen.getByRole('button', { name: 'Refresh activity' }));
  await waitFor(() => expect(screen.queryByLabelText('Automatic work status')).toBeNull());
  expect(screen.queryByLabelText('Automatic task ID')).toBeNull();
  expect(screen.queryByRole('button', { name: 'Inspect work' })).toBeNull();
  expect(screen.queryByText('Work lease expired')).toBeNull();
});

it('loads decision history on demand for the selected handoff and shows actor and reason only there', async () => {
  const client = mockActivity({
    getHandoffHistory: vi.fn(async () =>
      historyPage({
        decisions: [
          decision({
            revision: 9007199254740994n,
            action: 'approve_delivery',
            actorId: 'person:kit',
            reason: 'Second admin delivery ok',
          }),
          decision({ action: 'request_review', reason: 'Hold for second admin' }),
        ],
      }),
    ),
  });
  render(panel({ client }));
  await screen.findByText('handoff-1');
  expect(client.getHandoffHistory).not.toHaveBeenCalled();
  expect(screen.queryByRole('list', { name: 'Handoff decision history' })).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'Decision history' }));
  const list = await screen.findByRole('list', { name: 'Handoff decision history' });
  await waitFor(() =>
    expect(client.getHandoffHistory).toHaveBeenCalledWith(
      expect.objectContaining({ project: projectId, teamId, handoffId: 'handoff-1' }),
    ),
  );
  expect(
    vi.mocked(client.getHandoffHistory).mock.calls.every(([{ beforeRevision }]) => beforeRevision === undefined),
  ).toBe(true);
  expect(within(list).getByText('person:ada')).toBeVisible();
  expect(within(list).getByText('person:kit')).toBeVisible();
  expect(within(list).getByText('Hold for second admin')).toBeVisible();
  expect(within(list).getByText('Second admin delivery ok')).toBeVisible();
  expect(within(list).getByText('Request review')).toBeVisible();
  expect(within(list).getByText('Approve delivery')).toBeVisible();
  expect(screen.getByRole('button', { name: 'Pause' })).toBeVisible();
  expect(screen.getByRole('button', { name: 'Request review' })).toBeVisible();
  expect(screen.getByRole('button', { name: 'Cancel' })).toBeVisible();
  expect(screen.queryByText(/sealed|message body/i)).toBeNull();
});

it('pages earlier decisions with an exclusive beforeRevision cursor', async () => {
  const client = mockActivity({
    getHandoffHistory: vi.fn<ActivityClient['getHandoffHistory']>(async ({ beforeRevision }) => {
      if (beforeRevision === 40n) {
        return historyPage({
          decisions: [decision({ revision: 20n, action: 'cancel', reason: 'Earlier cancel' })],
          nextBeforeRevision: 0n,
        });
      }
      return historyPage({
        decisions: [decision({ revision: 40n, reason: 'Newest pause' })],
        nextBeforeRevision: 40n,
      });
    }),
  });
  render(panel({ client }));
  await screen.findByText('handoff-1');
  fireEvent.click(screen.getByRole('button', { name: 'Decision history' }));
  expect(await screen.findByText('Newest pause')).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'Load earlier decisions' }));
  await waitFor(() =>
    expect(client.getHandoffHistory).toHaveBeenCalledWith(
      expect.objectContaining({ handoffId: 'handoff-1', beforeRevision: 40n }),
    ),
  );
  expect(await screen.findByText('Earlier cancel')).toBeVisible();
  expect(screen.getByText('Newest pause')).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Load earlier decisions' })).toBeNull();
});

it('clears decision history when selection changes or the session tag is replaced', async () => {
  const first = historyPage({ decisions: [decision({ reason: 'First handoff pause' })] });
  const second = historyPage({
    decisions: [decision({ revision: 11n, reason: 'Second handoff pause', actorId: 'person:kit' })],
  });
  const client = mockActivity({
    getActivity: vi.fn(async () => ({
      entries: [entry({ handoffId: 'handoff-a' }), entry({ handoffId: 'handoff-b', revision: 11n })],
      canControl: true,
      canManageWork: false,
      agents: [],
    })),
    getHandoffHistory: vi.fn(async ({ handoffId }) => (handoffId === 'handoff-a' ? first : second)),
  });
  const view = render(panel({ client }));
  await screen.findByText('handoff-a');
  fireEvent.click(screen.getAllByRole('button', { name: 'Decision history' })[0]!);
  expect(await screen.findByText('First handoff pause')).toBeVisible();
  fireEvent.click(screen.getAllByRole('button', { name: 'Decision history' })[0]!);
  expect(await screen.findByText('Second handoff pause')).toBeVisible();
  expect(screen.queryByText('First handoff pause')).toBeNull();
  view.rerender(panel({ client, tag: 'rotated' }));
  await screen.findByText('handoff-a');
  expect(screen.queryByRole('list', { name: 'Handoff decision history' })).toBeNull();
  expect(screen.queryByText('Second handoff pause')).toBeNull();
});

it('ignores a late history reply after the selected handoff changes', async () => {
  let respond!: (value: HandoffHistory) => void;
  const pending = new Promise<HandoffHistory>((resolve) => {
    respond = resolve;
  });
  const client = mockActivity({
    getActivity: vi.fn(async () => ({
      entries: [entry({ handoffId: 'handoff-a' }), entry({ handoffId: 'handoff-b' })],
      canControl: false,
      canManageWork: false,
      agents: [],
    })),
    getHandoffHistory: vi.fn(async ({ handoffId }) => {
      if (handoffId === 'handoff-a') return pending;
      return historyPage({
        decisions: [decision({ revision: 7n, reason: 'Current selection', actorId: 'person:remy' })],
      });
    }),
  });
  render(panel({ client }));
  await screen.findByText('handoff-a');
  fireEvent.click(screen.getAllByRole('button', { name: 'Decision history' })[0]!);
  expect(await screen.findByText('Loading decision history…')).toBeVisible();
  fireEvent.click(screen.getAllByRole('button', { name: 'Decision history' })[0]!);
  expect(await screen.findByText('Current selection')).toBeVisible();
  respond(historyPage({ decisions: [decision({ reason: 'Stale selection' })] }));
  await act(() => Promise.resolve());
  expect(screen.queryByText('Stale selection')).toBeNull();
  expect(screen.getByText('Current selection')).toBeVisible();
});

it('clears history and activity when decision history access is revoked', async () => {
  const client = mockActivity({
    getHandoffHistory: vi
      .fn<ActivityClient['getHandoffHistory']>()
      .mockRejectedValue(new ConnectError('denied', Code.PermissionDenied)),
  });
  render(panel({ client }));
  await screen.findByText('handoff-1');
  fireEvent.click(screen.getByRole('button', { name: 'Decision history' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('do not have access');
  expect(screen.queryByRole('region', { name: 'Handoff paths' })).toBeNull();
  expect(screen.queryByText('handoff-1')).toBeNull();
  expect(screen.queryByRole('list', { name: 'Handoff decision history' })).toBeNull();
});

it('ends the session and drops history when the history credential expires', async () => {
  const signedOut = vi.fn();
  const client = mockActivity({
    getHandoffHistory: vi
      .fn<ActivityClient['getHandoffHistory']>()
      .mockRejectedValue(new ConnectError('expired', Code.Unauthenticated)),
  });
  render(panel({ client, onUnauthenticated: signedOut }));
  await screen.findByText('handoff-1');
  fireEvent.click(screen.getByRole('button', { name: 'Decision history' }));
  await waitFor(() => {
    expect(signedOut).toHaveBeenCalledOnce();
    expect(screen.queryAllByText('handoff-1')).toHaveLength(0);
    expect(screen.queryByRole('list', { name: 'Handoff decision history' })).toBeNull();
  });
});

it('does not retain history after hide and does not fetch until opened again', async () => {
  const client = mockActivity();
  render(panel({ client }));
  await screen.findByText('handoff-1');
  fireEvent.click(screen.getByRole('button', { name: 'Decision history' }));
  expect(await screen.findByText('Hold for review')).toBeVisible();
  const callsWhileOpen = vi.mocked(client.getHandoffHistory).mock.calls.length;
  expect(callsWhileOpen).toBeGreaterThan(0);
  fireEvent.click(screen.getByRole('button', { name: 'Hide history' }));
  expect(screen.queryByText('Hold for review')).toBeNull();
  expect(client.getHandoffHistory).toHaveBeenCalledTimes(callsWhileOpen);
  fireEvent.click(screen.getByRole('button', { name: 'Decision history' }));
  expect(await screen.findByText('Hold for review')).toBeVisible();
  expect(vi.mocked(client.getHandoffHistory).mock.calls.length).toBeGreaterThan(callsWhileOpen);
});

it('preserves pause and cancel actions while decision history is open', async () => {
  const client = mockActivity({
    getActivity: vi.fn(async () => ({
      entries: [entry({ status: 'paused' }) as HandoffEntry],
      canControl: true,
      canManageWork: false,
      agents: [],
    })),
  });
  render(panel({ client }));
  await screen.findByText('handoff-1');
  fireEvent.click(screen.getByRole('button', { name: 'Decision history' }));
  await screen.findByText('Hold for review');
  expect(screen.getByRole('button', { name: 'Resume' })).toBeVisible();
  expect(screen.getByRole('button', { name: 'Cancel' })).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Pause' })).toBeNull();
});

it('opens the latest matching decision history from an observed pair and tracks the row selection', async () => {
  const client = mockActivity({
    getActivity: vi.fn(async () => ({
      entries: [entry(), entry({ handoffId: 'latest', timestampMs: 1_700_000_000_100n })],
      canControl: true,
      canManageWork: false,
      agents: [],
    })),
  });
  render(panel({ client }));
  const path = await screen.findByRole('button', { name: /agent:quinn to agent:remy, 2 exchanges/ });
  fireEvent.click(path);
  expect(await screen.findByText('Hold for review')).toBeVisible();
  expect(client.getHandoffHistory).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ handoffId: 'latest' }));
  expect(path).toHaveAttribute('aria-pressed', 'true');
  expect(document.activeElement).toContainElement(screen.getByRole('button', { name: 'Hide history' }));
  fireEvent.click(screen.getByRole('button', { name: 'Hide history' }));
  expect(path).toHaveAttribute('aria-pressed', 'false');
  expect(screen.queryByText('Hold for review')).toBeNull();
});

it('keeps one roster-filtered activity view and closes stale history when membership or access ends', async () => {
  const current = entry({ handoffId: 'handoff-current', status: 'awaiting_review' });
  const departed = entry({
    handoffId: 'handoff-departed',
    recipientAgentId: 'agent:sage',
    status: 'awaiting_review',
    revision: 2n,
    timestampMs: 1_700_000_000_050n,
  });
  const getActivity = vi.fn(async () => ({
    entries: [current, departed],
    canControl: true,
    canManageWork: false,
    agents: [
      presenceAgent({ agentId: 'agent:quinn' }),
      presenceAgent({ agentId: 'agent:remy' }),
      presenceAgent({ agentId: 'agent:sage' }),
    ],
  }));
  const client = mockActivity({
    getActivity,
    getHandoffHistory: vi.fn(async ({ handoffId }: { handoffId: string }) =>
      historyPage({
        decisions: [
          decision({
            reason: handoffId === departed.handoffId ? 'Hold for departed peer' : 'Hold for current peer',
            actorId: 'person:ada',
          }),
        ],
      }),
    ),
  });
  const queries = new QueryClient();
  const view = render(panel({ client, queries, memberIds: ['agent:quinn', 'agent:remy', 'agent:sage'] }));

  const activityList = await screen.findByRole('list', { name: 'Handoff activity' });
  expect(within(activityList).getByText('handoff-departed')).toBeVisible();
  expect(within(activityList).getByText('handoff-current')).toBeVisible();
  expect(screen.getByRole('heading', { name: /Handoff activity/ })).toHaveTextContent('2');
  const paths = screen.getByRole('region', { name: 'Handoff paths' });
  expect(within(paths).getByRole('button', { name: /agent:quinn to agent:sage/ })).toBeVisible();
  expect(within(paths).getByRole('button', { name: /agent:quinn to agent:remy/ })).toBeVisible();
  expect(within(screen.getByRole('list', { name: 'Agent presence' })).getByText('agent:sage')).toBeVisible();

  const departedRow = within(activityList).getByText('handoff-departed').closest('li');
  expect(departedRow).toBeTruthy();
  fireEvent.click(
    screen.getByRole('button', {
      name: /agent:quinn to agent:sage, Awaiting a second administrator, handoff-departed/,
    }),
  );
  expect(await screen.findByText('Hold for departed peer')).toBeVisible();
  fireEvent.click(within(departedRow!).getByRole('button', { name: 'Cancel' }));
  expect(await screen.findByRole('dialog')).toBeVisible();

  view.rerender(panel({ client, queries, memberIds: ['agent:quinn', 'agent:remy'] }));
  const filtered = await screen.findByRole('list', { name: 'Handoff activity' });
  expect(within(filtered).getByText('handoff-current')).toBeVisible();
  expect(within(filtered).queryByText('handoff-departed')).toBeNull();
  expect(screen.getByRole('heading', { name: /Handoff activity/ })).toHaveTextContent('1');
  expect(screen.queryByRole('button', { name: /agent:quinn to agent:sage/ })).toBeNull();
  expect(screen.queryByText('Hold for departed peer')).toBeNull();
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(within(screen.getByRole('list', { name: 'Agent presence' })).queryByText('agent:sage')).toBeNull();
  expect(client.controlHandoff).not.toHaveBeenCalled();

  fireEvent.click(within(filtered).getByRole('button', { name: 'Decision history' }));
  expect(await screen.findByText('Hold for current peer')).toBeVisible();
  expect(screen.queryByText('Hold for departed peer')).toBeNull();
  view.rerender(panel({ client, queries, memberIds: [] }));
  expect(screen.getByText('No handoffs between current members on this page.')).toBeVisible();
  expect(screen.queryByText('Hold for current peer')).toBeNull();
  expect(screen.queryByRole('region', { name: 'Handoff paths' })).toBeNull();

  view.rerender(panel({ client, queries, memberIds: ['agent:quinn', 'agent:remy'] }));
  expect(screen.queryByText('Hold for current peer')).toBeNull();
  getActivity.mockRejectedValueOnce(new ConnectError('denied', Code.PermissionDenied));
  fireEvent.click(screen.getByRole('button', { name: 'Refresh activity' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('do not have access');
  expect(screen.queryByRole('list', { name: 'Handoff activity' })).toBeNull();
  expect(screen.queryByRole('region', { name: 'Handoff paths' })).toBeNull();
  expect(screen.queryByRole('list', { name: 'Handoff decision history' })).toBeNull();
  expect(screen.queryByText('Hold for current peer')).toBeNull();

  view.rerender(panel({ client, queries }));
  getActivity.mockResolvedValueOnce({
    entries: [current, departed],
    canControl: true,
    canManageWork: false,
    agents: [],
  });
  fireEvent.click(screen.getByRole('button', { name: 'Refresh activity' }));
  const standalone = await screen.findByRole('list', { name: 'Handoff activity' });
  expect(within(standalone).getByText('handoff-departed')).toBeVisible();
  expect(within(standalone).getByText('handoff-current')).toBeVisible();
  expect(screen.getByRole('heading', { name: /Handoff activity/ })).toHaveTextContent('2');
});

it('opens only the pending reply history and drops the pair on roster loss, acknowledgment or denial', async () => {
  const original = entry({ handoffId: 'original-request', replyTo: '', status: 'acknowledged' });
  const reply = entry({
    handoffId: 'pending-reply',
    replyTo: original.handoffId,
    senderAgentId: original.recipientAgentId,
    recipientAgentId: original.senderAgentId,
    status: 'prepared',
  });
  const activity = { entries: [reply, original], agents: [], canControl: true, canManageWork: false };
  const getActivity = vi.fn<ActivityClient['getActivity']>(async () => activity);
  const client = mockActivity({ getActivity });
  const queries = new QueryClient();
  const memberIds = [original.senderAgentId, original.recipientAgentId];
  const view = render(panel({ client, queries, memberIds }));
  const region = { name: 'Pending replies' };
  const pending = await screen.findByRole('region', region);
  const button = within(pending).getByRole('button', { name: /agent:remy to agent:quinn, prepared, pending-reply/ });
  fireEvent.click(button);
  await waitFor(() =>
    expect(client.getHandoffHistory).toHaveBeenCalledExactlyOnceWith(
      expect.objectContaining({ handoffId: reply.handoffId }),
    ),
  );
  expect(button).toHaveAttribute('aria-pressed', 'true');
  expect(document.activeElement).toContainElement(screen.getByRole('button', { name: 'Hide history' }));
  expect(getActivity).toHaveBeenCalledTimes(1);

  view.rerender(panel({ client, queries, memberIds: [original.senderAgentId] }));
  expect(screen.queryByRole('region', region)).toBeNull();
  expect(screen.queryByRole('button', { name: 'Hide history' })).toBeNull();
  view.rerender(panel({ client, queries, memberIds }));
  expect(await screen.findByRole('region', region)).toBeVisible();

  const refresh = () => fireEvent.click(screen.getByRole('button', { name: 'Refresh activity' }));
  getActivity.mockResolvedValueOnce({ ...activity, entries: [{ ...reply, status: 'acknowledged' }, original] });
  refresh();
  await waitFor(() => expect(screen.queryByRole('region', region)).toBeNull());
  expect(screen.getByRole('list', { name: 'Handoff activity' })).toBeVisible();
  refresh();
  expect(await screen.findByRole('region', region)).toBeVisible();
  getActivity.mockRejectedValueOnce(new ConnectError('denied', Code.PermissionDenied));
  refresh();
  expect(await screen.findByRole('alert')).toHaveTextContent('do not have access');
  expect(screen.queryByRole('region', region)).toBeNull();
  expect(client.controlHandoff).not.toHaveBeenCalled();
});

it('opens decision history from a pending delivery review without reloading activity or mutating the hold', async () => {
  const pending = entry({
    handoffId: 'review-hold',
    status: 'awaiting_review',
    replyTo: 'msg-private-body',
  });
  const older = entry({
    handoffId: 'queued-peer',
    status: 'queued',
    revision: 2n,
    timestampMs: 1_700_000_000_050n,
  });
  const getActivity = vi.fn<ActivityClient['getActivity']>(async (_project, _team, _signal, before) => {
    if (before === 'review-hold') {
      return {
        agents: [],
        entries: [older],
        canControl: true,
        canManageWork: false,
      };
    }
    return {
      agents: [],
      entries: [pending, older],
      canControl: true,
      canManageWork: false,
      nextBeforeHandoffId: 'review-hold',
    };
  });
  const getHandoffHistory = vi.fn(async ({ beforeRevision }: { beforeRevision?: bigint }) => {
    if (beforeRevision === 9n) {
      return historyPage({
        decisions: [decision({ revision: 8n, reason: 'Earlier hold', actorId: 'person:kit' })],
        nextBeforeRevision: 0n,
      });
    }
    return historyPage({
      decisions: [decision({ revision: 9n, reason: 'Request second look', actorId: 'person:ada' })],
      nextBeforeRevision: 9n,
    });
  });
  const client = mockActivity({
    getActivity,
    getHandoffHistory,
    controlHandoff: vi.fn(async () => {
      throw new Error('Delivery reviews must not mutate');
    }),
  });
  const view = render(panel({ client, team: 'team-a' }));
  const reviews = await screen.findByRole('region', { name: 'Delivery reviews' });
  expect(within(reviews).getByText(/another Project administrator/i)).toBeVisible();
  expect(within(reviews).getByText(/only releases delivery/i)).toBeVisible();
  expect(within(reviews).queryByRole('button', { name: /Approve/i })).toBeNull();
  expect(within(reviews).queryByText(/msg-private-body|sealed|message body|tool approval/i)).toBeNull();
  const activityCalls = getActivity.mock.calls.length;
  const row = within(reviews).getByRole('button', {
    name: /agent:quinn to agent:remy, Awaiting a second administrator, review-hold/,
  });
  fireEvent.click(row);
  expect(await screen.findByText('Request second look')).toBeVisible();
  expect(getHandoffHistory).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ handoffId: 'review-hold' }));
  expect(getActivity).toHaveBeenCalledTimes(activityCalls);
  expect(row).toHaveAttribute('aria-pressed', 'true');
  expect(screen.getByRole('button', { name: 'Approve delivery' })).toBeVisible();
  expect(screen.getByRole('button', { name: 'Hide history' })).toBeVisible();
  expect(document.activeElement).toContainElement(screen.getByRole('button', { name: 'Hide history' }));

  fireEvent.click(screen.getByRole('button', { name: 'Load earlier decisions' }));
  expect(await screen.findByText('Earlier hold')).toBeVisible();
  expect(screen.getByText('Request second look')).toBeVisible();
  expect(getHandoffHistory).toHaveBeenLastCalledWith(expect.objectContaining({ beforeRevision: 9n }));

  fireEvent.click(screen.getByRole('button', { name: 'Older handoffs' }));
  expect(await screen.findByText('queued-peer')).toBeVisible();
  expect(screen.queryByRole('region', { name: 'Delivery reviews' })).toBeNull();
  expect(screen.queryByRole('list', { name: 'Handoff decision history' })).toBeNull();

  fireEvent.click(screen.getByRole('button', { name: 'Latest handoffs' }));
  expect(await screen.findByRole('region', { name: 'Delivery reviews' })).toBeVisible();

  view.rerender(panel({ client, team: 'team-b' }));
  expect(await screen.findByRole('region', { name: 'Delivery reviews' })).toBeVisible();
  expect(screen.queryByRole('list', { name: 'Handoff decision history' })).toBeNull();

  getActivity.mockRejectedValueOnce(new ConnectError('denied', Code.PermissionDenied));
  fireEvent.click(screen.getByRole('button', { name: 'Refresh activity' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('do not have access');
  expect(screen.queryByRole('region', { name: 'Delivery reviews' })).toBeNull();
  expect(screen.queryByRole('list', { name: 'Handoff activity' })).toBeNull();
  expect(client.controlHandoff).not.toHaveBeenCalled();
});

it('traces a selected original to its inverse replies and opens that reply history without extra activity fetches', async () => {
  const original = {
    ...entry({ handoffId: 'msg-request-9', replyTo: '', status: 'accepted' }),
    automaticTaskId: '0123456789abcdef0123456789abcdef',
    automaticWorkStatus: 'claimed' as const,
    requestedWork: { roleId: 'reviewer', budget: 3n, requiredCapabilities: ['verify'] },
  };
  const reply = entry({
    handoffId: 'msg-reply-9',
    senderAgentId: 'agent:remy',
    recipientAgentId: 'agent:quinn',
    replyTo: 'msg-request-9',
    status: 'queued',
    revision: 11n,
  });
  const client = mockActivity({
    getActivity: vi.fn(async () => ({
      entries: [original, reply],
      canControl: true,
      canManageWork: false,
      agents: [],
    })),
    getHandoffHistory: vi.fn(async ({ handoffId }) =>
      historyPage({
        decisions: [
          decision({
            reason: handoffId === 'msg-reply-9' ? 'Reply pause' : 'Original pause',
            actorId: handoffId === 'msg-reply-9' ? 'person:remy' : 'person:ada',
          }),
        ],
      }),
    ),
  });
  render(panel({ client }));
  const list = await screen.findByRole('list', { name: 'Handoff activity' });
  expect(within(list).getAllByText('msg-request-9').length).toBeGreaterThan(0);
  const activityCalls = vi.mocked(client.getActivity).mock.calls.length;
  fireEvent.click(within(list).getAllByRole('button', { name: 'Decision history' })[0]!);
  const exchange = await screen.findByRole('region', { name: 'Correlated handoff exchange' });
  expect(within(exchange).getByText('Correlated replies')).toBeVisible();
  expect(within(exchange).getByRole('button', { name: /reply, msg-reply-9, queued/ })).toBeVisible();
  expect(await screen.findByText('Original pause')).toBeVisible();
  expect(client.getActivity).toHaveBeenCalledTimes(activityCalls);
  fireEvent.click(within(exchange).getByRole('button', { name: /reply, msg-reply-9, queued/ }));
  expect(await screen.findByText('Reply pause')).toBeVisible();
  expect(screen.queryByText('Original pause')).toBeNull();
  expect(client.getHandoffHistory).toHaveBeenCalledWith(expect.objectContaining({ handoffId: 'msg-reply-9' }));
  expect(client.getActivity).toHaveBeenCalledTimes(activityCalls);
  const replyExchange = screen.getByRole('region', { name: 'Correlated handoff exchange' });
  expect(within(replyExchange).getByText('Original request')).toBeVisible();
  expect(within(replyExchange).queryByText('Work claimed')).toBeNull();
  expect(
    within(replyExchange).getByRole('button', {
      name: /original request, msg-request-9, accepted, agent:quinn to agent:remy/,
    }),
  ).toBeVisible();
  expect(screen.queryByText(/sealed|message body/i)).toBeNull();
});

it('states when a reply parent is missing from the bounded activity page', async () => {
  const client = mockActivity({
    getActivity: vi.fn(async () => ({
      entries: [
        entry({
          handoffId: 'msg-reply-only',
          senderAgentId: 'agent:remy',
          recipientAgentId: 'agent:quinn',
          replyTo: 'msg-request-missing',
          status: 'queued',
        }),
      ],
      canControl: false,
      canManageWork: false,
      agents: [],
    })),
  });
  render(panel({ client }));
  const list = await screen.findByRole('list', { name: 'Handoff activity' });
  expect(within(list).getByText('msg-reply-only')).toBeVisible();
  fireEvent.click(within(list).getByRole('button', { name: 'Decision history' }));
  const exchange = await screen.findByRole('region', { name: 'Correlated handoff exchange' });
  expect(within(exchange).getByRole('status')).toHaveTextContent('Original request is not on this activity page.');
  expect(within(exchange).queryByRole('button')).toBeNull();
});

it('clears correlated exchange selection when the team changes or access is revoked', async () => {
  const entries = [
    entry({ handoffId: 'msg-request-9', replyTo: '', status: 'accepted' }),
    entry({
      handoffId: 'msg-reply-9',
      senderAgentId: 'agent:remy',
      recipientAgentId: 'agent:quinn',
      replyTo: 'msg-request-9',
      status: 'queued',
    }),
  ];
  const client = mockActivity({
    getActivity: vi.fn(async () => ({
      entries,
      canControl: true,
      canManageWork: false,
      agents: [],
    })),
  });
  const view = render(panel({ client, team: 'team-a' }));
  const list = await screen.findByRole('list', { name: 'Handoff activity' });
  fireEvent.click(within(list).getAllByRole('button', { name: 'Decision history' })[0]!);
  expect(await screen.findByRole('region', { name: 'Correlated handoff exchange' })).toBeVisible();
  view.rerender(panel({ client, team: 'team-b' }));
  const nextList = await screen.findByRole('list', { name: 'Handoff activity' });
  expect(screen.queryByRole('region', { name: 'Correlated handoff exchange' })).toBeNull();
  expect(screen.queryByRole('list', { name: 'Handoff decision history' })).toBeNull();

  fireEvent.click(within(nextList).getAllByRole('button', { name: 'Decision history' })[0]!);
  expect(await screen.findByRole('region', { name: 'Correlated handoff exchange' })).toBeVisible();
  vi.mocked(client.getActivity).mockRejectedValueOnce(new ConnectError('denied', Code.PermissionDenied));
  fireEvent.click(screen.getByRole('button', { name: 'Refresh activity' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('do not have access');
  expect(screen.queryByRole('region', { name: 'Correlated handoff exchange' })).toBeNull();
  expect(screen.queryByRole('list', { name: 'Handoff activity' })).toBeNull();
});

it('navigates a six-entry review cycle through reply and forward links without extra reads', async () => {
  const request = entry({ handoffId: 'msg-request-1', replyTo: '', status: 'accepted', revision: 1n });
  const implementReply = entry({
    handoffId: 'msg-reply-1',
    senderAgentId: 'agent:remy',
    recipientAgentId: 'agent:quinn',
    replyTo: 'msg-request-1',
    status: 'acknowledged',
    revision: 2n,
  });
  const reviewForward = {
    ...entry({
      handoffId: 'msg-forward-1',
      senderAgentId: 'agent:quinn',
      recipientAgentId: 'agent:sage',
      replyTo: '',
      status: 'accepted',
      revision: 3n,
    }),
    forwardedFrom: 'msg-reply-1',
    automaticTaskId: '0123456789abcdef0123456789abcdef',
    automaticWorkStatus: 'claimed' as const,
    requestedWork: { roleId: 'reviewer', budget: 2n, requiredCapabilities: ['verify'] },
  };
  const reviewReply = entry({
    handoffId: 'msg-reply-2',
    senderAgentId: 'agent:sage',
    recipientAgentId: 'agent:quinn',
    replyTo: 'msg-forward-1',
    status: 'acknowledged',
    revision: 4n,
  });
  const revisionForward = {
    ...entry({
      handoffId: 'msg-forward-2',
      senderAgentId: 'agent:quinn',
      recipientAgentId: 'agent:remy',
      replyTo: '',
      status: 'accepted',
      revision: 5n,
    }),
    forwardedFrom: 'msg-reply-2',
  };
  const revisionReply = entry({
    handoffId: 'msg-reply-3',
    senderAgentId: 'agent:remy',
    recipientAgentId: 'agent:quinn',
    replyTo: 'msg-forward-2',
    status: 'queued',
    revision: 6n,
  });
  const entries = [request, implementReply, reviewForward, reviewReply, revisionForward, revisionReply];
  const client = mockActivity({
    getActivity: vi.fn(async () => ({
      entries,
      canControl: true,
      canManageWork: true,
      agents: [],
    })),
    getHandoffHistory: vi.fn(async ({ handoffId }) =>
      historyPage({ decisions: [decision({ reason: `Pause ${handoffId}`, actorId: 'person:ada' })] }),
    ),
  });
  render(panel({ client }));
  const list = await screen.findByRole('list', { name: 'Handoff activity' });
  const activityCalls = vi.mocked(client.getActivity).mock.calls.length;
  const firstRow = within(list)
    .getAllByRole('listitem')
    .find((item) => item.id.endsWith('msg-request-1'));
  expect(firstRow).toBeTruthy();
  fireEvent.click(within(firstRow!).getByRole('button', { name: 'Decision history' }));
  let exchange = await screen.findByRole('region', { name: 'Correlated handoff exchange' });
  expect(within(exchange).getByText('Correlated replies')).toBeVisible();
  fireEvent.click(within(exchange).getByRole('button', { name: /reply, msg-reply-1, acknowledged/ }));
  expect(await screen.findByText('Pause msg-reply-1')).toBeVisible();
  exchange = screen.getByRole('region', { name: 'Correlated handoff exchange' });
  expect(within(exchange).getByText('Forwarded requests')).toBeVisible();
  fireEvent.click(
    within(exchange).getByRole('button', {
      name: /forwarded request, msg-forward-1, accepted, Work claimed/,
    }),
  );
  expect(await screen.findByText('Pause msg-forward-1')).toBeVisible();
  exchange = screen.getByRole('region', { name: 'Correlated handoff exchange' });
  expect(within(exchange).getByText('Previous reply')).toBeVisible();
  expect(
    within(exchange).getByRole('button', {
      name: /previous reply, msg-reply-1, acknowledged, agent:remy to agent:quinn/,
    }),
  ).toBeVisible();
  fireEvent.click(within(exchange).getByRole('button', { name: /reply, msg-reply-2, acknowledged/ }));
  expect(await screen.findByText('Pause msg-reply-2')).toBeVisible();
  exchange = screen.getByRole('region', { name: 'Correlated handoff exchange' });
  fireEvent.click(
    within(exchange).getByRole('button', {
      name: /forwarded request, msg-forward-2, accepted, agent:quinn to agent:remy/,
    }),
  );
  expect(await screen.findByText('Pause msg-forward-2')).toBeVisible();
  exchange = screen.getByRole('region', { name: 'Correlated handoff exchange' });
  fireEvent.click(within(exchange).getByRole('button', { name: /reply, msg-reply-3, queued/ }));
  expect(await screen.findByText('Pause msg-reply-3')).toBeVisible();
  exchange = screen.getByRole('region', { name: 'Correlated handoff exchange' });
  fireEvent.click(within(exchange).getByRole('button', { name: /original request, msg-forward-2, accepted/ }));
  expect(await screen.findByText('Pause msg-forward-2')).toBeVisible();
  exchange = screen.getByRole('region', { name: 'Correlated handoff exchange' });
  fireEvent.click(within(exchange).getByRole('button', { name: /previous reply, msg-reply-2, acknowledged/ }));
  expect(await screen.findByText('Pause msg-reply-2')).toBeVisible();
  exchange = screen.getByRole('region', { name: 'Correlated handoff exchange' });
  fireEvent.click(
    within(exchange).getByRole('button', {
      name: /original request, msg-forward-1, accepted, Work claimed/,
    }),
  );
  expect(await screen.findByText('Pause msg-forward-1')).toBeVisible();
  expect(client.getActivity).toHaveBeenCalledTimes(activityCalls);
  expect(screen.queryByText(/sealed|message body/i)).toBeNull();
});

it('hides Work on a forward link when the operator lacks work access', async () => {
  const reply = entry({
    handoffId: 'msg-reply-1',
    senderAgentId: 'agent:remy',
    recipientAgentId: 'agent:quinn',
    replyTo: 'msg-request-1',
    status: 'acknowledged',
  });
  const forward = {
    ...entry({
      handoffId: 'msg-forward-1',
      senderAgentId: 'agent:quinn',
      recipientAgentId: 'agent:sage',
      replyTo: '',
      status: 'accepted',
    }),
    forwardedFrom: 'msg-reply-1',
    automaticTaskId: '0123456789abcdef0123456789abcdef',
    automaticWorkStatus: 'claimed' as const,
    requestedWork: { roleId: 'reviewer', budget: 2n, requiredCapabilities: ['verify'] },
  };
  const client = mockActivity({
    getActivity: vi.fn(async () => ({
      entries: [entry({ handoffId: 'msg-request-1', replyTo: '', status: 'accepted' }), reply, forward],
      canControl: false,
      canManageWork: false,
      agents: [],
    })),
  });
  render(panel({ client }));
  const list = await screen.findByRole('list', { name: 'Handoff activity' });
  const row = within(list)
    .getAllByRole('listitem')
    .find((item) => item.id.endsWith('msg-reply-1'));
  expect(row).toBeTruthy();
  fireEvent.click(within(row!).getByRole('button', { name: 'Decision history' }));
  const exchange = await screen.findByRole('region', { name: 'Correlated handoff exchange' });
  expect(
    within(exchange).getByRole('button', {
      name: /forwarded request, msg-forward-1, accepted, agent:quinn to agent:sage/,
    }),
  ).toBeVisible();
  expect(within(exchange).queryByText('Work claimed')).toBeNull();
  expect(within(exchange).queryByLabelText('Automatic work status')).toBeNull();
});

it('shows the pinned Agent before a first handoff and removes presence on access loss', async () => {
  const agents = [
    {
      agentId: 'remy',
      agentRevision: 9007199254740993n,
      availability: 'blocked',
      condition: 'approval',
      deliveryCapability: 'on_user_prompt',
      expiresAtMs: BigInt(Date.now() + 60_000),
    },
  ];
  const schema = teamCollaboration.GetActivityResponseSchema;
  const bytes = toBinary(schema, create(schema, { agents }));
  const request = vi
    .fn<typeof fetch>()
    .mockResolvedValueOnce(new Response(Uint8Array.from(bytes), { headers: { 'content-type': 'application/proto' } }))
    .mockResolvedValueOnce(Response.json({ code: 'permission_denied' }, { status: 403 }));
  vi.stubGlobal('fetch', request);
  render(page());
  const list = await screen.findByRole('list', { name: 'Agent presence' });
  expect(within(list).getByText('remy')).toBeVisible();
  expect(within(list).getByText('Revision 9007199254740993')).toBeVisible();
  expect(within(list).getByText('Waiting for approval')).toBeVisible();
  expect(screen.getByRole('heading', { name: 'Waiting for a person' })).toBeVisible();
  expect(screen.queryByRole('region', { name: 'Handoff paths' })).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'Refresh activity' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('do not have access');
  expect(screen.queryByRole('list', { name: 'Agent presence' })).toBeNull();
  expect(screen.queryByText('remy')).toBeNull();
  expect(screen.queryByRole('heading', { name: 'Waiting for a person' })).toBeNull();
});

it('loads the latest page with three GetActivity arguments and replaces rows when paging older', async () => {
  const newest = entry({ handoffId: 'msg-newest', timestampMs: 1_700_000_000_200n });
  const older = entry({ handoffId: 'msg-older', timestampMs: 1_700_000_000_100n });
  const client = mockActivity({
    getActivity: vi.fn(async (_project, _team, _signal, before) => {
      if (before === 'msg-newest') {
        return { agents: [], entries: [older], canControl: true, canManageWork: false };
      }
      return {
        agents: [],
        entries: [newest],
        canControl: true,
        canManageWork: false,
        nextBeforeHandoffId: 'msg-newest',
      };
    }),
  });
  render(panel({ client }));
  expect(await screen.findByText('msg-newest')).toBeVisible();
  expect(screen.queryByText('msg-older')).toBeNull();
  expect(client.getActivity).toHaveBeenCalledExactlyOnceWith(projectId, teamId, expect.any(AbortSignal));
  expect(vi.mocked(client.getActivity).mock.calls[0]).toHaveLength(3);
  fireEvent.click(screen.getByRole('button', { name: 'Older handoffs' }));
  expect(await screen.findByText('msg-older')).toBeVisible();
  expect(screen.queryByText('msg-newest')).toBeNull();
  await waitFor(() =>
    expect(client.getActivity).toHaveBeenCalledWith(projectId, teamId, expect.any(AbortSignal), 'msg-newest'),
  );
  expect(screen.getByRole('button', { name: 'Latest handoffs' })).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Older handoffs' })).toBeNull();
});

it('returns to the latest page after a missing exclusive cursor and keeps three-arg reads there', async () => {
  const newest = entry({ handoffId: 'msg-newest' });
  const client = mockActivity({
    getActivity: vi.fn(async (_project, _team, _signal, before) => {
      if (before === 'msg-gone') throw new ConnectError('cursor gone', Code.NotFound);
      if (before === 'msg-newest') {
        return {
          agents: [],
          entries: [entry({ handoffId: 'msg-older' })],
          canControl: false,
          canManageWork: false,
          nextBeforeHandoffId: 'msg-gone',
        };
      }
      return {
        agents: [],
        entries: [newest],
        canControl: false,
        canManageWork: false,
        nextBeforeHandoffId: 'msg-newest',
      };
    }),
  });
  render(panel({ client }));
  await screen.findByText('msg-newest');
  fireEvent.click(screen.getByRole('button', { name: 'Older handoffs' }));
  expect(await screen.findByText('msg-older')).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'Older handoffs' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('This page is no longer available.');
  expect(screen.queryByText('msg-older')).toBeNull();
  expect(screen.getByRole('button', { name: 'Latest handoffs' })).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'Latest handoffs' }));
  expect(await screen.findByText('msg-newest')).toBeVisible();
  const latestCalls = vi.mocked(client.getActivity).mock.calls.filter((call) => call.length === 3);
  expect(latestCalls.length).toBeGreaterThan(0);
  expect(latestCalls.at(-1)).toEqual([projectId, teamId, expect.any(AbortSignal)]);
});

it('clears history, dialogs and Work details while paging older or back to latest', async () => {
  const newest = {
    ...entry({ handoffId: 'msg-newest', replyTo: '', status: 'queued' }),
    automaticTaskId,
    requestedWork: { roleId: 'reviewer', budget: 10n, requiredCapabilities: [] },
  };
  const older = retirementReady({ handoffId: 'msg-retire' });
  const client = mockActivity({
    getActivity: vi.fn(async (_project, _team, _signal, before) => {
      if (before === 'msg-newest') {
        return { agents: [], entries: [older], canControl: true, canManageWork: true };
      }
      return {
        agents: [],
        entries: [newest],
        canControl: true,
        canManageWork: true,
        nextBeforeHandoffId: 'msg-newest',
      };
    }),
    getHandoffHistory: vi.fn(async () => historyPage({ decisions: [decision({ reason: 'Hold newest' })] })),
  });
  render(panel({ client }));
  const list = await screen.findByRole('list', { name: 'Handoff activity' });
  fireEvent.click(within(list).getByRole('button', { name: 'Decision history' }));
  expect(await screen.findByText('Hold newest')).toBeVisible();
  fireEvent.click(within(list).getByRole('button', { name: 'Inspect work' }));
  expect(await screen.findByRole('textbox', { name: 'Task ID' })).toHaveValue(automaticTaskId);
  fireEvent.click(screen.getByRole('button', { name: 'Older handoffs' }));
  expect(await screen.findByText('msg-retire')).toBeVisible();
  expect(screen.queryByText('msg-newest')).toBeNull();
  expect(screen.queryByText('Hold newest')).toBeNull();
  expect(screen.queryByRole('list', { name: 'Handoff decision history' })).toBeNull();
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(screen.queryByDisplayValue(automaticTaskId)).toBeNull();
  expect(screen.getByRole('button', { name: 'Retire' })).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'Retire' }));
  expect(await screen.findByRole('dialog')).toBeVisible();
  // The modal hides the page chrome from the accessibility tree while open.
  fireEvent.click(screen.getByRole('button', { name: 'Latest handoffs', hidden: true }));
  expect(await screen.findByText('msg-newest')).toBeVisible();
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(screen.queryByText('msg-retire')).toBeNull();
  expect(screen.queryByRole('button', { name: 'Retire' })).toBeNull();
});

it('retires an exhausted handoff from an older page and refreshes that cursor page', async () => {
  const retired = retirementReady({ handoffId: 'msg-retire', status: 'retired', revision: 9007199254740994n });
  let olderPage: HandoffActivity = {
    agents: [],
    canControl: true,
    canManageWork: false,
    entries: [retirementReady({ handoffId: 'msg-retire' })],
  };
  const client = mockActivity({
    getActivity: vi.fn(async (_project, _team, _signal, before) => {
      if (before === 'msg-newest') return olderPage;
      return {
        agents: [],
        entries: [entry({ handoffId: 'msg-newest' })],
        canControl: true,
        canManageWork: false,
        nextBeforeHandoffId: 'msg-newest',
      };
    }),
    controlHandoff: vi.fn(async () => {
      olderPage = { agents: [], canControl: true, canManageWork: false, entries: [retired] };
      return retired;
    }),
  });
  render(panel({ client }));
  await screen.findByText('msg-newest');
  fireEvent.click(screen.getByRole('button', { name: 'Older handoffs' }));
  await screen.findByRole('button', { name: 'Retire' });
  fireEvent.click(screen.getByRole('button', { name: 'Retire' }));
  const dialog = within(await screen.findByRole('dialog'));
  fireEvent.change(dialog.getByLabelText('Reason'), { target: { value: 'Release blocked inbox' } });
  fireEvent.click(dialog.getByRole('button', { name: 'Confirm retire' }));
  await waitFor(() =>
    expect(client.controlHandoff).toHaveBeenCalledWith(
      expect.objectContaining({ handoffId: 'msg-retire', action: 'retire' }),
    ),
  );
  expect(await screen.findByLabelText('Retired handoff')).toHaveTextContent('Retired');
  expect(screen.queryByRole('button', { name: 'Retire' })).toBeNull();
  expect(vi.mocked(client.getActivity).mock.calls.some((call) => call[3] === 'msg-newest' && call.length === 4)).toBe(
    true,
  );
});

it('resets the activity cursor when the team changes and clears selection on a hidden tab', async () => {
  const client = mockActivity({
    getActivity: vi.fn(async (_project, _team, _signal, before) => {
      if (before === 'msg-newest') {
        return {
          agents: [],
          entries: [entry({ handoffId: 'msg-older' })],
          canControl: false,
          canManageWork: false,
        };
      }
      return {
        agents: [],
        entries: [entry({ handoffId: 'msg-newest' })],
        canControl: false,
        canManageWork: false,
        nextBeforeHandoffId: 'msg-newest',
      };
    }),
    getHandoffHistory: vi.fn(async () => historyPage({ decisions: [decision({ reason: 'Scoped pause' })] })),
  });
  const view = render(panel({ client, team: 'team-a' }));
  await screen.findByText('msg-newest');
  fireEvent.click(screen.getByRole('button', { name: 'Older handoffs' }));
  expect(await screen.findByText('msg-older')).toBeVisible();
  fireEvent.click(screen.getByRole('button', { name: 'Decision history' }));
  expect(await screen.findByRole('list', { name: 'Handoff decision history' })).toBeVisible();
  expect(screen.getByText('Scoped pause')).toBeVisible();
  const visibility = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('hidden');
  fireEvent(document, new Event('visibilitychange'));
  expect(screen.queryByText('Scoped pause')).toBeNull();
  expect(screen.queryByRole('list', { name: 'Handoff decision history' })).toBeNull();
  visibility.mockReturnValue('visible');
  fireEvent(document, new Event('visibilitychange'));
  expect(await screen.findByText('msg-older')).toBeVisible();
  view.rerender(panel({ client, team: 'team-b' }));
  expect(await screen.findByText('msg-newest')).toBeVisible();
  expect(screen.queryByText('msg-older')).toBeNull();
  expect(screen.getByRole('button', { name: 'Older handoffs' })).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Latest handoffs' })).toBeNull();
  const newTeamReads = vi.mocked(client.getActivity).mock.calls.filter((call) => call[1] === 'team-b');
  expect(newTeamReads).toEqual([[projectId, 'team-b', expect.any(AbortSignal)]]);
});

it('keeps polling the exclusive cursor page while it stays visible', async () => {
  activityRefresh.intervalMs = pollMs;
  vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible');
  const client = mockActivity({
    getActivity: vi.fn(async (_project, _team, _signal, before) => {
      if (before === 'msg-newest') {
        return {
          agents: [],
          entries: [entry({ handoffId: 'msg-older' })],
          canControl: false,
          canManageWork: false,
        };
      }
      return {
        agents: [],
        entries: [entry({ handoffId: 'msg-newest' })],
        canControl: false,
        canManageWork: false,
        nextBeforeHandoffId: 'msg-newest',
      };
    }),
  });
  render(panel({ client }));
  await screen.findByText('msg-newest');
  fireEvent.click(screen.getByRole('button', { name: 'Older handoffs' }));
  expect(await screen.findByText('msg-older')).toBeVisible();
  const beforePoll = vi.mocked(client.getActivity).mock.calls.filter((call) => call[3] === 'msg-newest').length;
  await waitFor(
    () =>
      expect(
        vi.mocked(client.getActivity).mock.calls.filter((call) => call[3] === 'msg-newest').length,
      ).toBeGreaterThan(beforePoll),
    { timeout: pollMs * 8 },
  );
  expect(screen.getByText('msg-older')).toBeVisible();
  expect(screen.queryByText('msg-newest')).toBeNull();
});

const reviewTaskId = '0123456789abcdef0123456789abcdef';

function completeReviewRequest(overrides: Partial<HandoffEntry> = {}): HandoffEntry {
  return {
    ...entry({
      handoffId: 'msg-forward-1',
      senderAgentId: 'agent:quinn',
      recipientAgentId: 'agent:sage',
      status: 'acknowledged',
      replyTo: '',
    }),
    forwardedFrom: 'msg-reply-1',
    automaticTaskId: reviewTaskId,
    automaticWorkStatus: 'completed',
    requestedWork: { roleId: 'reviewer', budget: 3n, requiredCapabilities: ['verify'] },
    ...overrides,
  };
}

function sixStepReviewCycle(review: HandoffEntry = completeReviewRequest()): HandoffEntry[] {
  return [
    entry({
      handoffId: 'msg-request-1',
      senderAgentId: 'agent:quinn',
      recipientAgentId: 'agent:remy',
      status: 'acknowledged',
      replyTo: '',
      revision: 1n,
    }),
    entry({
      handoffId: 'msg-reply-1',
      senderAgentId: 'agent:remy',
      recipientAgentId: 'agent:quinn',
      status: 'acknowledged',
      replyTo: 'msg-request-1',
      revision: 2n,
    }),
    review,
    entry({
      handoffId: 'msg-reply-2',
      senderAgentId: 'agent:sage',
      recipientAgentId: 'agent:quinn',
      status: 'acknowledged',
      replyTo: review.handoffId,
      revision: 4n,
    }),
    {
      ...entry({
        handoffId: 'msg-forward-2',
        senderAgentId: 'agent:quinn',
        recipientAgentId: 'agent:remy',
        status: 'acknowledged',
        replyTo: '',
        revision: 5n,
      }),
      forwardedFrom: 'msg-reply-2',
    },
    entry({
      handoffId: 'msg-reply-3',
      senderAgentId: 'agent:remy',
      recipientAgentId: 'agent:quinn',
      status: 'acknowledged',
      replyTo: 'msg-forward-2',
      revision: 6n,
    }),
  ];
}

it('offers View review cycle only for selected acknowledged role requests with completed Work', async () => {
  const review = completeReviewRequest();
  const claimed = completeReviewRequest({
    handoffId: 'msg-claimed',
    automaticWorkStatus: 'claimed',
  });
  const client = mockActivity({
    getActivity: vi.fn(async () => ({
      agents: [],
      canControl: false,
      canManageWork: true,
      entries: [review, claimed, entry({ handoffId: 'msg-plain', status: 'acknowledged', replyTo: '' })],
    })),
    getReviewCycle: vi.fn(async () => sixStepReviewCycle(review)),
  });
  render(panel({ client }));
  const list = await screen.findByRole('list', { name: 'Handoff activity' });
  expect(screen.queryByRole('button', { name: 'View review cycle' })).toBeNull();

  const reviewRow = within(list)
    .getAllByRole('listitem')
    .find((item) => item.id.endsWith('msg-forward-1'));
  fireEvent.click(within(reviewRow!).getByRole('button', { name: 'Decision history' }));
  expect(await screen.findByRole('button', { name: 'View review cycle' })).toBeVisible();

  fireEvent.click(within(reviewRow!).getByRole('button', { name: 'Hide history' }));
  expect(screen.queryByRole('button', { name: 'View review cycle' })).toBeNull();

  const claimedRow = within(list)
    .getAllByRole('listitem')
    .find((item) => item.id.endsWith('msg-claimed'));
  fireEvent.click(within(claimedRow!).getByRole('button', { name: 'Decision history' }));
  expect(screen.queryByRole('button', { name: 'View review cycle' })).toBeNull();
});

it('hides View review cycle when the client has no getReviewCycle method', async () => {
  const review = completeReviewRequest();
  const client = mockActivity({
    getActivity: vi.fn(async () => ({
      agents: [],
      canControl: false,
      canManageWork: true,
      entries: [review],
    })),
  });
  render(panel({ client }));
  const list = await screen.findByRole('list', { name: 'Handoff activity' });
  fireEvent.click(within(list).getByRole('button', { name: 'Decision history' }));
  expect(await screen.findByRole('region', { name: 'Correlated handoff exchange' })).toBeVisible();
  expect(screen.queryByRole('button', { name: 'View review cycle' })).toBeNull();
});

it('loads a six-step review cycle from the selected role request without private bodies', async () => {
  const review = completeReviewRequest();
  const cycle = sixStepReviewCycle(review);
  const getReviewCycle = vi.fn(async () => cycle);
  const client = mockActivity({
    getActivity: vi.fn(async () => ({
      agents: [],
      canControl: false,
      canManageWork: true,
      entries: [review],
    })),
    getReviewCycle,
  });
  render(panel({ client }));
  const list = await screen.findByRole('list', { name: 'Handoff activity' });
  fireEvent.click(within(list).getByRole('button', { name: 'Decision history' }));
  fireEvent.click(await screen.findByRole('button', { name: 'View review cycle' }));
  const steps = await screen.findByRole('list', { name: 'Review cycle steps' });
  for (const label of [
    'Original assignment',
    'Implementation',
    'Review request',
    'Feedback',
    'Revision request',
    'Final reply',
  ]) {
    expect(within(steps).getByText(label)).toBeVisible();
  }
  expect(within(steps).getByText('msg-request-1')).toBeVisible();
  expect(within(steps).getByText('msg-reply-3')).toBeVisible();
  expect(getReviewCycle).toHaveBeenCalled();
  expect(getReviewCycle).toHaveBeenLastCalledWith(
    expect.objectContaining({
      project: projectId,
      teamId,
      reviewHandoffId: 'msg-forward-1',
    }),
  );
  expect(screen.queryByText(/sealed|message body/i)).toBeNull();
});

it('clears an open review cycle on paging and when the tab is hidden', async () => {
  const review = completeReviewRequest();
  const client = mockActivity({
    getActivity: vi.fn(async (_project, _team, _signal, before) => {
      if (before === 'msg-forward-1') {
        return {
          agents: [],
          entries: [entry({ handoffId: 'msg-older', status: 'acknowledged', replyTo: '' })],
          canControl: false,
          canManageWork: true,
        };
      }
      return {
        agents: [],
        entries: [review],
        canControl: false,
        canManageWork: true,
        nextBeforeHandoffId: 'msg-forward-1',
      };
    }),
    getReviewCycle: vi.fn(async () => sixStepReviewCycle(review)),
  });
  render(panel({ client }));
  const list = await screen.findByRole('list', { name: 'Handoff activity' });
  fireEvent.click(within(list).getByRole('button', { name: 'Decision history' }));
  fireEvent.click(await screen.findByRole('button', { name: 'View review cycle' }));
  expect(await screen.findByRole('list', { name: 'Review cycle steps' })).toBeVisible();

  fireEvent.click(screen.getByRole('button', { name: 'Older handoffs' }));
  expect(await screen.findByText('msg-older')).toBeVisible();
  expect(screen.queryByRole('list', { name: 'Review cycle steps' })).toBeNull();
  expect(screen.queryByRole('button', { name: 'View review cycle' })).toBeNull();

  fireEvent.click(screen.getByRole('button', { name: 'Latest handoffs' }));
  const latest = await screen.findByRole('list', { name: 'Handoff activity' });
  fireEvent.click(within(latest).getByRole('button', { name: 'Decision history' }));
  fireEvent.click(await screen.findByRole('button', { name: 'View review cycle' }));
  expect(await screen.findByRole('list', { name: 'Review cycle steps' })).toBeVisible();

  const visibility = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('hidden');
  fireEvent(document, new Event('visibilitychange'));
  expect(screen.queryByRole('list', { name: 'Review cycle steps' })).toBeNull();
  expect(screen.queryByRole('button', { name: 'View review cycle' })).toBeNull();
  visibility.mockReturnValue('visible');
});

it('propagates review-cycle permission loss through the parent activity handlers', async () => {
  const review = completeReviewRequest();
  const client = mockActivity({
    getActivity: vi.fn(async () => ({
      agents: [],
      canControl: false,
      canManageWork: true,
      entries: [review],
    })),
    getReviewCycle: vi.fn(async () => {
      throw new ConnectError('denied', Code.PermissionDenied);
    }),
  });
  render(panel({ client }));
  const list = await screen.findByRole('list', { name: 'Handoff activity' });
  fireEvent.click(within(list).getByRole('button', { name: 'Decision history' }));
  fireEvent.click(await screen.findByRole('button', { name: 'View review cycle' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('do not have access');
  expect(screen.queryByRole('list', { name: 'Handoff activity' })).toBeNull();
  expect(screen.queryByRole('list', { name: 'Review cycle steps' })).toBeNull();
});
