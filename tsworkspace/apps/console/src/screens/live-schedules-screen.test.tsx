import { clone, create } from '@bufbuild/protobuf';
import { timestampFromDate } from '@bufbuild/protobuf/wkt';
import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { ScheduleProjectionSchema, type CreateSchedule, type ScheduleProjection } from '@trogonai/proto';
import { afterEach, describe, expect, it, vi } from 'vitest';

import type { SchedulesClient, SchedulesClients } from '@/features/schedules/client';
import { emptyScheduleDraft } from '@/features/schedules/draft';
import { SchedulerServiceError } from '@/features/schedules/faults';
import type { SchedulerIdentity } from '@/features/schedules/http/wire';
import { commandFromDraft, projectionFromCommand } from '@/features/schedules/model';
import { LIVE_REFRESH_MS } from '@/features/schedules/queries';
import { renderApp } from '@/test/render-app';

const identity: SchedulerIdentity = {
  principalId: 'alice',
  source: 'session',
  scheduleIdPrefix: 'bc2ce38e6a0c5811',
  deliveryPrefix: 't3code.due.v1.person.alice.',
};
const id = 'sch_bc2ce38e-6a0c-5811-0000-000000000001';
const subject = `${identity.deliveryPrefix}refresh`;

/** A list row: the scheduler never sends the message with a list. */
function row(overrides: { completed?: boolean } = {}): ScheduleProjection {
  const projected = projectionFromCommand(commandFromDraft({ ...emptyScheduleDraft(), scheduleId: id, subject }));
  projected.completed = overrides.completed ?? false;
  return projected;
}

class LiveStub implements SchedulesClient {
  rows: ScheduleProjection[] = [row()];
  failure: Error | undefined;
  refusal: Error | undefined;
  created: CreateSchedule[] = [];
  lists = 0;
  private read<T>(value: () => T): Promise<T> {
    return this.failure ? Promise.reject(this.failure) : Promise.resolve(value());
  }
  list() {
    this.lists += 1;
    return this.read(() =>
      this.rows.map((entry) => {
        const listed = clone(ScheduleProjectionSchema, entry);
        listed.message = undefined;
        return listed;
      }),
    );
  }
  get(wanted: string) {
    return this.read(() => {
      const entry = this.rows.find((candidate) => candidate.scheduleId === wanted);
      return entry && clone(ScheduleProjectionSchema, entry);
    });
  }
  async create(command: CreateSchedule) {
    if (this.refusal) throw this.refusal;
    this.created.push(command);
    const projected = projectionFromCommand(command);
    this.rows.push(projected);
    return projected;
  }
  private async setStatus(kind: 'paused' | 'scheduled') {
    if (this.refusal) throw this.refusal;
    this.rows[0]!.status = create(ScheduleProjectionSchema, { status: { kind: { case: kind, value: {} } } }).status;
  }
  pause = () => this.setStatus('paused');
  resume = () => this.setStatus('scheduled');
  async remove(wanted: string) {
    this.rows = this.rows.filter((entry) => entry.scheduleId !== wanted);
  }
}

function renderLive(path: string, setup: (stub: LiveStub) => void = () => undefined, who = async () => identity) {
  const stub = new LiveStub();
  setup(stub);
  const clients: SchedulesClients = { forProject: () => stub, service: { whoAmI: who } };
  return { stub, ...renderApp(path, undefined, clients) };
}

const demoWords = /in-memory|mock|demo\b|fixture|illustrative/i;

afterEach(() => {
  vi.useRealTimers();
});

describe('live schedule list', () => {
  it('shows the schedules, whose they are and no demo wording', async () => {
    renderLive('/schedules');
    expect(await screen.findByRole('link', { name: id })).toBeInTheDocument();
    expect(screen.getByText('Not planned yet')).toBeInTheDocument();
    const note = await screen.findByRole('note');
    expect(note).toHaveTextContent('Signed in as alice.');
    expect(note).toHaveTextContent('every project shows the same ones');
    expect(screen.queryByText('Preview')).not.toBeInTheDocument();
    expect(screen.queryByText('Sample data')).not.toBeInTheDocument();
    expect(within(screen.getByRole('main')).queryByText(demoWords)).not.toBeInTheDocument();
  });

  it('still marks the other pages as sample data', async () => {
    renderLive('/projects');
    expect(await screen.findByText('Sample data')).toBeInTheDocument();
  });

  it('does not claim the configured operator name is who signed in', async () => {
    renderLive('/schedules', undefined, async () => ({ ...identity, source: 'operator' }));
    const note = await screen.findByRole('note');
    expect(note).toHaveTextContent('Signed in as the operator of this Console. The scheduler knows you as alice.');
    expect(note).not.toHaveTextContent('override');
  });

  it('names the local development override', async () => {
    renderLive('/schedules', undefined, async () => ({ ...identity, source: 'local-override' }));
    expect(await screen.findByRole('note')).toHaveTextContent('local development override');
  });

  it('refreshes on its own and keeps the last rows when a refresh fails', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const { stub } = renderLive('/schedules');
    await screen.findByRole('link', { name: id });
    stub.rows[0]!.nextOccurrenceAt = timestampFromDate(new Date('2027-01-15T09:00:00Z'));
    await act(() => vi.advanceTimersByTimeAsync(LIVE_REFRESH_MS));
    expect(await screen.findByText('2027-01-15T09:00:00Z')).toBeInTheDocument();

    stub.failure = new SchedulerServiceError('SERVICE_UNAVAILABLE', 'The scheduler could not be reached.');
    await act(() => vi.advanceTimersByTimeAsync(LIVE_REFRESH_MS));
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not refresh schedules');
    expect(screen.getByRole('link', { name: id })).toBeInTheDocument();

    stub.failure = new SchedulerServiceError('SIGNED_OUT', 'Sign in to the Console.');
    await act(() => vi.advanceTimersByTimeAsync(LIVE_REFRESH_MS));
    await waitFor(() => expect(screen.queryByRole('link', { name: id })).not.toBeInTheDocument());
    expect(screen.getByRole('alert')).toHaveTextContent('Sign in to the Console.');
  });

  it.each([
    ['SIGNED_OUT', 'Sign in to the Console to see and manage your schedules.'],
    ['SERVICE_UNAVAILABLE', 'The scheduler is not configured.'],
    ['SERVICE_UNAVAILABLE', 'The scheduler could not be reached.'],
    ['SCHEDULER_TOO_OLD', 'Upgrade the scheduler to see your schedules here.'],
  ])('reports %s plainly: %s', async (reason, message) => {
    const error = new SchedulerServiceError(reason, message);
    renderLive(
      '/schedules',
      (stub) => {
        stub.failure = error;
      },
      () => Promise.reject(error),
    );
    const alert = await screen.findByRole('alert');
    expect(alert).toHaveTextContent('Could not load schedules');
    expect(alert).toHaveTextContent(reason);
    expect(alert).toHaveTextContent(message);
    expect(screen.queryByText('No schedules yet')).not.toBeInTheDocument();
  });
});

describe('navigation count', () => {
  it('stays quiet and asks once when the scheduler is down', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const consoleError = vi.spyOn(console, 'error').mockImplementation(() => undefined);
    const { stub } = renderLive('/projects', (live) => {
      live.failure = new SchedulerServiceError('SERVICE_UNAVAILABLE', 'The scheduler could not be reached.');
    });
    const link = await screen.findByRole('link', { name: 'Schedules' });
    await waitFor(() => expect(stub.lists).toBe(1));
    await act(() => vi.advanceTimersByTimeAsync(LIVE_REFRESH_MS * 3));
    expect(stub.lists).toBe(1);
    expect(link).toHaveTextContent(/^Schedules$/);
    expect(consoleError).not.toHaveBeenCalled();
    consoleError.mockRestore();
  });
});

describe('live schedule detail', () => {
  it('shows the message and truthful wording, and drives the lifecycle', async () => {
    const user = userEvent.setup();
    renderLive(`/schedules/${id}`);
    await screen.findByRole('heading', { name: subject });
    expect(screen.getByText('application/json')).toBeInTheDocument();
    expect(within(screen.getByRole('main')).queryByText(demoWords)).not.toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Pause schedule' }));
    await user.click(await screen.findByRole('button', { name: 'Resume schedule' }));
    await screen.findByRole('button', { name: 'Pause schedule' });
    await user.click(screen.getByRole('button', { name: 'Remove schedule' }));
    const dialog = await screen.findByRole('alertdialog');
    expect(dialog).toHaveTextContent('its id cannot be used again');
    expect(dialog).not.toHaveTextContent('demo');
    await user.click(within(dialog).getByRole('button', { name: 'Remove schedule' }));
    expect(await screen.findByText('No schedules yet')).toBeInTheDocument();
  });

  it('shows a refusal and keeps the schedule on screen', async () => {
    const user = userEvent.setup();
    renderLive(`/schedules/${id}`, (stub) => {
      stub.refusal = new SchedulerServiceError('SCHEDULE_ALREADY_PAUSED', 'The schedule is already paused.');
    });
    await user.click(await screen.findByRole('button', { name: 'Pause schedule' }));
    const alert = await screen.findByRole('alert');
    expect(alert).toHaveTextContent('SCHEDULE_ALREADY_PAUSED');
    expect(alert).toHaveTextContent('The schedule is already paused.');
    expect(screen.getByRole('heading', { name: subject })).toBeInTheDocument();
  });

  it('copes with a scheduler that does not report the message', async () => {
    renderLive(`/schedules/${id}`, (stub) => {
      stub.rows[0]!.message = undefined;
    });
    expect(await screen.findByText(/does not report the message/)).toBeInTheDocument();
  });

  it('says a missing schedule may still be on its way', async () => {
    renderLive('/schedules/sch_bc2ce38e-6a0c-5811-0000-0000000000ff');
    expect(await screen.findByRole('heading', { name: 'Schedule not found' })).toBeInTheDocument();
    expect(screen.getByText(/this page keeps looking/)).toBeInTheDocument();
  });
});

describe('live schedule form', () => {
  it('creates with an owned id on the fixed delivery prefix and offers no sampling', async () => {
    const user = userEvent.setup();
    const { stub } = renderLive('/schedules/new');
    const task = await screen.findByLabelText('Task name');
    expect(screen.queryByLabelText('Sample latest from subject')).not.toBeInTheDocument();
    expect(within(screen.getByRole('main')).queryByText(demoWords)).not.toBeInTheDocument();
    expect(screen.getByLabelText<HTMLInputElement>('Schedule id').value).toMatch(/^sch_bc2ce38e-6a0c-5811-/);

    await user.type(task, 'two.tokens');
    await user.click(screen.getByRole('button', { name: 'Create schedule' }));
    expect(await screen.findByText(/without dots, wildcards or spaces/)).toBeInTheDocument();
    expect(stub.created).toHaveLength(0);

    await user.clear(task);
    await user.type(task, 'nightly');
    await user.click(screen.getByRole('button', { name: 'Create schedule' }));
    await screen.findByRole('heading', { name: `${identity.deliveryPrefix}nightly` });
    expect(stub.created[0]?.delivery?.kind.value).toMatchObject({ subject: `${identity.deliveryPrefix}nightly` });
    expect(stub.created[0]?.delivery?.kind.value?.source).toBeUndefined();
  });

  it("refuses an id outside the person's prefix", async () => {
    const user = userEvent.setup();
    const { stub } = renderLive('/schedules/new');
    await user.type(await screen.findByLabelText('Task name'), 'nightly');
    const field = screen.getByLabelText('Schedule id');
    await user.clear(field);
    await user.type(field, 'sch_00000000-0000-4000-8000-000000000001');
    await user.click(screen.getByRole('button', { name: 'Create schedule' }));
    expect(await screen.findByText(/mark the schedule as yours/)).toBeInTheDocument();
    expect(stub.created).toHaveLength(0);
  });

  it('shows why the scheduler refused a create and keeps the form', async () => {
    const user = userEvent.setup();
    renderLive('/schedules/new', (stub) => {
      stub.refusal = new SchedulerServiceError('SCHEDULE_ALREADY_EXISTS', 'A schedule already uses this id.');
    });
    await user.type(await screen.findByLabelText('Task name'), 'nightly');
    await user.click(screen.getByRole('button', { name: 'Create schedule' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('SCHEDULE_ALREADY_EXISTS');
    expect(screen.getByLabelText('Task name')).toHaveValue('nightly');
  });

  it('asks a signed-out person to sign in instead of offering the form', async () => {
    renderLive('/schedules/new', undefined, () =>
      Promise.reject(new SchedulerServiceError('SIGNED_OUT', 'Sign in to the Console.')),
    );
    expect(await screen.findByRole('alert')).toHaveTextContent('Sign in to the Console.');
    expect(screen.queryByRole('button', { name: 'Create schedule' })).not.toBeInTheDocument();
  });
});
