import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { slackLink } from './external';
import { fakeClient, fakeRest, json, message, renderInspector, thread } from './test-support';

const open = { channel: 'general', thread: 't-1' };
const rootUrl = 'https://app.slack.com/archives/C0123ABC/p1730000000000001';
const copyUrl = 'https://app.slack.com/archives/C0123ABC/p1730000000000002';
const lateUrl = 'https://app.slack.com/archives/C0123ABC/p1730000000000003';

const client = () =>
  fakeClient({
    getThread: vi.fn(async (..._args: any[]) =>
      thread('t-1', [
        message('m-root', 'Imported external thread.'),
        message('m-sent', 'A recorded Slack delivery.'),
        message('m-none', 'A reply with no delivery receipt.'),
      ]),
    ),
  });

const article = (text: string) => screen.getAllByRole('article').find((node) => within(node).queryByText(text))!;

beforeEach(() => localStorage.clear());

describe('slack links', () => {
  it('accepts only plain Slack archive links', () => {
    expect(slackLink(rootUrl)).toBe(rootUrl);
    expect(slackLink('https://app.slack.com/archives/G0123ABC/p1730000')).toBeDefined();
    for (const bad of [
      'http://app.slack.com/archives/C0123ABC/p1730000000000001',
      'https://evil.example/archives/C0123ABC/p1730000000000001',
      'https://app.slack.com:444/archives/C0123ABC/p1730000000000001',
      'https://user:pass@app.slack.com/archives/C0123ABC/p1730000000000001',
      `${rootUrl}?x=1`,
      `${rootUrl}#frag`,
      'https://app.slack.com/archives/D0123ABC/p1730000000000001',
      'https://app.slack.com/archives/C0123ABC/p123',
      'javascript:alert(1)',
      'not a url',
      undefined,
      42,
    ]) {
      expect(slackLink(bad), String(bad)).toBeUndefined();
    }
  });
});

describe('external delivery panel', () => {
  it('links the Slack thread and shows each message delivery status, refreshing on request', async () => {
    let late = false;
    const rest = fakeRest((path) => {
      expect(path).toBe('/board/v1alpha1/boards/brd-1/threads/t-1/external');
      return json({
        threadId: 't-1',
        origin: { key: 'slack-test', url: rootUrl },
        messages: [
          { id: 'm-root', originUrl: rootUrl },
          { id: 'm-sent', copyUrl },
          ...(late ? [{ id: 'm-none', copyUrl: lateUrl }] : []),
        ],
      });
    });
    renderInspector(client(), open, rest);
    const panel = await screen.findByRole('region', { name: 'External delivery' });
    const link = await within(panel).findByRole('link', { name: 'Open Slack thread' });
    expect(link).toHaveAttribute('href', rootUrl);
    expect(link).toHaveAttribute('target', '_blank');
    expect(link.getAttribute('rel')).toContain('noopener');

    expect(within(article('Imported external thread.')).getByText('Imported from Slack')).toBeInTheDocument();
    expect(within(article('Imported external thread.')).getByRole('link', { name: 'View in Slack' })).toHaveAttribute(
      'href',
      rootUrl,
    );
    expect(within(article('A recorded Slack delivery.')).getByText('Delivered')).toBeInTheDocument();
    expect(within(article('A recorded Slack delivery.')).getByRole('link', { name: 'View in Slack' })).toHaveAttribute(
      'href',
      copyUrl,
    );
    const unrecorded = article('A reply with no delivery receipt.');
    expect(within(unrecorded).getByText('No delivery recorded')).toBeInTheDocument();
    expect(within(unrecorded).queryByText('Pending')).toBeNull();
    expect(within(unrecorded).queryByText('Failed')).toBeNull();

    late = true;
    await userEvent.click(within(panel).getByRole('button', { name: 'Refresh external delivery' }));
    await waitFor(() =>
      expect(within(article('A reply with no delivery receipt.')).getByText('Delivered')).toBeInTheDocument(),
    );
    expect(
      within(article('A reply with no delivery receipt.')).getByRole('link', { name: 'View in Slack' }),
    ).toHaveAttribute('href', lateUrl);
  });

  it('removes the links and statuses it showed when a refresh is denied', async () => {
    let revoked = false;
    const rest = fakeRest(() => {
      if (revoked) throw new Error('permission denied');
      return json({
        threadId: 't-1',
        origin: { url: rootUrl },
        messages: [
          { id: 'm-root', originUrl: rootUrl },
          { id: 'm-sent', copyUrl },
        ],
      });
    });
    renderInspector(client(), open, rest);
    const panel = await screen.findByRole('region', { name: 'External delivery' });
    expect(await within(panel).findByRole('link', { name: 'Open Slack thread' })).toBeInTheDocument();
    expect(screen.getAllByRole('link', { name: 'View in Slack' })).toHaveLength(2);

    revoked = true;
    await userEvent.click(within(panel).getByRole('button', { name: 'Refresh external delivery' }));
    expect(await within(panel).findByText('External delivery unavailable.')).toBeInTheDocument();
    expect(screen.queryByRole('link', { name: 'Open Slack thread' })).toBeNull();
    expect(screen.queryByRole('link', { name: 'View in Slack' })).toBeNull();
    for (const status of ['Imported from Slack', 'Delivered', 'No delivery recorded']) {
      expect(screen.queryByText(status), status).toBeNull();
    }
    expect(screen.getByText('A recorded Slack delivery.')).toBeInTheDocument();
  });

  it('says when no external thread is linked and shows no message statuses', async () => {
    const rest = fakeRest(() => json({ threadId: 't-1', origin: null, messages: [{ id: 'm-sent', copyUrl }] }));
    renderInspector(client(), open, rest);
    const panel = await screen.findByRole('region', { name: 'External delivery' });
    expect(await within(panel).findByText('No external thread linked.')).toBeInTheDocument();
    expect(screen.queryByText('Delivered')).toBeNull();
    expect(screen.queryByText('No delivery recorded')).toBeNull();
  });

  it('treats unsafe links as absent', async () => {
    const rest = fakeRest(() =>
      json({
        threadId: 't-1',
        origin: { url: rootUrl },
        messages: [{ id: 'm-sent', copyUrl: 'https://evil.example/archives/C0123ABC/p1730000000000002' }],
      }),
    );
    renderInspector(client(), open, rest);
    await screen.findByRole('link', { name: 'Open Slack thread' });
    expect(within(article('A recorded Slack delivery.')).getByText('No delivery recorded')).toBeInTheDocument();
    expect(within(article('A recorded Slack delivery.')).queryByRole('link')).toBeNull();
  });

  it('shows the records as unavailable when the read fails or names another thread', async () => {
    const failing = fakeRest(() => json({ message: 'External records unavailable.' }, 503));
    const first = renderInspector(client(), open, failing);
    const panel = await screen.findByRole('region', { name: 'External delivery' });
    expect(await within(panel).findByText('External delivery unavailable.')).toBeInTheDocument();
    expect(within(panel).queryByRole('link')).toBeNull();
    expect(await screen.findByText('A recorded Slack delivery.')).toBeInTheDocument();
    first.unmount();

    renderInspector(
      client(),
      open,
      fakeRest(() => json({ threadId: 't-2', origin: { url: rootUrl }, messages: [] })),
    );
    expect(
      await within(await screen.findByRole('region', { name: 'External delivery' })).findByText(
        'External delivery unavailable.',
      ),
    ).toBeInTheDocument();
  });
});
