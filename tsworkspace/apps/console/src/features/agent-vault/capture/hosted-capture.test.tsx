import type { Stripe } from '@stripe/stripe-js';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { ToastProvider } from '@/components/ui/toaster';

import { AddCardDialog } from '../components/add-dialogs';
import { ReplaceSecretDialog } from '../components/item-dialogs';
import type { VaultItemDetail } from '../domain/view';
import { CardCaptureProvider, type CardCaptureMode } from './context';
import { selectCardCaptureMode } from './select';
import { createStripeCardCapture, type HostedCardCapture, type HostedCardSession } from './stripe';

const client = {
  captureCard: vi.fn(),
  addPaymentCard: vi.fn(),
  replaceSecret: vi.fn(),
};

vi.mock('../context', () => ({ useAgentVaultClient: () => client }));

const PAN = '4242424242424242';

interface FakeProvider {
  capture: HostedCardCapture;
  confirm: ReturnType<typeof vi.fn>;
  change(state: { complete: boolean; error?: string }): void;
  listening(): boolean;
}

function fakeProvider(): FakeProvider {
  let listener: Parameters<HostedCardSession['onChange']>[0] | undefined;
  const confirm = vi.fn(async () => ({ handle: 'pm_test_123' }));
  const capture: HostedCardCapture = {
    mount: async () => ({
      onChange: (next) => {
        listener = next;
      },
      confirm,
      destroy: () => undefined,
    }),
  };
  return { capture, confirm, change: (state) => listener?.(state), listening: () => listener !== undefined };
}

function renderIn(mode: CardCaptureMode, ui: React.ReactNode) {
  const queryClient = new QueryClient({ defaultOptions: { mutations: { retry: false } } });
  return render(
    <QueryClientProvider client={queryClient}>
      <ToastProvider>
        <CardCaptureProvider mode={mode}>{ui}</CardCaptureProvider>
      </ToastProvider>
    </QueryClientProvider>,
  );
}

beforeEach(() => {
  client.captureCard.mockReset();
  client.addPaymentCard.mockReset().mockResolvedValue({ itemId: 'item-1', kind: 'payment_card' });
  client.replaceSecret.mockReset();
});

describe('selectCardCaptureMode', () => {
  it('keeps the fake path unless the service client is selected, whatever the key', () => {
    expect(selectCardCaptureMode(undefined, 'pk_test_x').kind).toBe('fake');
    expect(selectCardCaptureMode('fake', undefined).kind).toBe('fake');
  });

  it('is unconfigured for the service client without a key', () => {
    expect(selectCardCaptureMode('service', undefined).kind).toBe('unconfigured');
    expect(selectCardCaptureMode('service', '  ').kind).toBe('unconfigured');
  });

  it('is hosted for the service client with a key', () => {
    expect(selectCardCaptureMode('service', 'pk_test_x').kind).toBe('hosted');
  });
});

describe('createStripeCardCapture', () => {
  function fakeStripe(result: unknown) {
    const element = { mount: vi.fn(), on: vi.fn(), destroy: vi.fn() };
    const createPaymentMethod = vi.fn(async () => result);
    const stripe = { elements: () => ({ create: () => element }), createPaymentMethod } as unknown as Stripe;
    return { stripe, element, createPaymentMethod };
  }

  it('loads with the publishable key and returns only the payment method id', async () => {
    const { stripe, element, createPaymentMethod } = fakeStripe({ paymentMethod: { id: 'pm_abc' } });
    const load = vi.fn(async () => stripe);
    const host = document.createElement('div');

    const session = await createStripeCardCapture('pk_test_key', load).mount(host);
    const handle = await session.confirm({ cardholderName: 'Ada Lovelace' });

    expect(load).toHaveBeenCalledWith('pk_test_key');
    expect(element.mount).toHaveBeenCalledWith(host);
    expect(handle).toEqual({ handle: 'pm_abc' });
    expect(createPaymentMethod).toHaveBeenCalledWith({
      type: 'card',
      card: element,
      billing_details: { name: 'Ada Lovelace' },
    });
    session.destroy();
    expect(element.destroy).toHaveBeenCalled();
  });

  it('surfaces the provider error and a failed load', async () => {
    const { stripe } = fakeStripe({ error: { message: 'Your card was declined.' } });
    const session = await createStripeCardCapture('pk', async () => stripe).mount(document.createElement('div'));
    await expect(session.confirm({ cardholderName: 'A' })).rejects.toThrow('Your card was declined.');
    await expect(createStripeCardCapture('pk', async () => null).mount(document.createElement('div'))).rejects.toThrow(
      /could not be loaded/,
    );
  });
});

describe('AddCardDialog with the hosted element', () => {
  it('sends only the handle, with no card fields in the form', async () => {
    const user = userEvent.setup();
    const provider = fakeProvider();
    renderIn({ kind: 'hosted', capture: provider.capture }, <AddCardDialog open onOpenChange={() => undefined} />);

    await screen.findByTestId('hosted-card-element');
    expect(screen.queryByLabelText('Card number')).not.toBeInTheDocument();
    expect(screen.queryByLabelText('Security code')).not.toBeInTheDocument();
    await waitFor(() => expect(provider.listening()).toBe(true));
    provider.change({ complete: true });
    await user.type(screen.getByLabelText('Name on card'), 'Ada Lovelace');
    await user.type(screen.getByLabelText('Nickname (optional)'), 'Travel');
    await waitFor(() => expect(screen.getByRole('button', { name: 'Add card' })).toBeEnabled());
    await user.click(screen.getByRole('button', { name: 'Add card' }));

    await waitFor(() => expect(client.addPaymentCard).toHaveBeenCalledTimes(1));
    expect(client.captureCard).not.toHaveBeenCalled();
    expect(provider.confirm).toHaveBeenCalledWith({ cardholderName: 'Ada Lovelace' });
    const payload = client.addPaymentCard.mock.calls[0]?.[0];
    expect(payload.capture).toEqual({ handle: 'pm_test_123' });
    expect(JSON.stringify(payload)).not.toContain(PAN);
    expect(Object.keys(payload.capture)).toEqual(['handle']);
  });

  it('shows the provider failure and does not call the service', async () => {
    const user = userEvent.setup();
    const provider = fakeProvider();
    provider.confirm.mockRejectedValueOnce(new Error('Your card was declined.'));
    renderIn({ kind: 'hosted', capture: provider.capture }, <AddCardDialog open onOpenChange={() => undefined} />);

    await screen.findByTestId('hosted-card-element');
    await waitFor(() => expect(provider.listening()).toBe(true));
    provider.change({ complete: true });
    await user.type(screen.getByLabelText('Name on card'), 'Ada');
    await user.click(screen.getByRole('button', { name: 'Add card' }));

    expect(await screen.findByText('Your card was declined.')).toBeInTheDocument();
    expect(client.addPaymentCard).not.toHaveBeenCalled();
  });

  it('refuses an incomplete card without calling the provider', async () => {
    const user = userEvent.setup();
    const provider = fakeProvider();
    renderIn({ kind: 'hosted', capture: provider.capture }, <AddCardDialog open onOpenChange={() => undefined} />);

    await screen.findByTestId('hosted-card-element');
    await waitFor(() => expect(provider.listening()).toBe(true));
    await user.type(screen.getByLabelText('Name on card'), 'Ada');
    await user.click(screen.getByRole('button', { name: 'Add card' }));

    expect(await screen.findByText('Enter a complete card to continue.')).toBeInTheDocument();
    expect(provider.confirm).not.toHaveBeenCalled();
    expect(client.addPaymentCard).not.toHaveBeenCalled();
  });
});

describe('AddCardDialog without capture configured', () => {
  it('says card capture is not configured and cannot submit', () => {
    renderIn({ kind: 'unconfigured' }, <AddCardDialog open onOpenChange={() => undefined} />);

    expect(screen.getByText(/Card capture is not configured/)).toBeInTheDocument();
    expect(screen.queryByLabelText('Card number')).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Add card' })).toBeDisabled();
    expect(client.addPaymentCard).not.toHaveBeenCalled();
  });
});

describe('AddCardDialog on the demo backend', () => {
  it('keeps the plain card fields', () => {
    renderIn({ kind: 'fake' }, <AddCardDialog open onOpenChange={() => undefined} />);

    expect(screen.getByLabelText('Card number')).toBeInTheDocument();
    expect(screen.getByLabelText('Security code')).toBeInTheDocument();
  });
});

describe('ReplaceSecretDialog for a card', () => {
  const item = { itemId: 'item-1', kind: 'payment_card', label: 'Visa' } as unknown as VaultItemDetail;

  it('is disabled with an explanation when card capture is not configured', () => {
    renderIn({ kind: 'unconfigured' }, <ReplaceSecretDialog item={item} open onOpenChange={() => undefined} />);

    expect(screen.getByText(/Card capture is not configured/)).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Replace' })).toBeDisabled();
  });

  it('sends only the handle the hosted element returns, with no card fields in the form', async () => {
    const user = userEvent.setup();
    const provider = fakeProvider();
    client.replaceSecret.mockResolvedValue(undefined);
    renderIn(
      { kind: 'hosted', capture: provider.capture },
      <ReplaceSecretDialog item={item} open onOpenChange={() => undefined} />,
    );

    await screen.findByTestId('hosted-card-element');
    expect(screen.queryByLabelText('Card number')).not.toBeInTheDocument();
    expect(screen.queryByLabelText('Security code')).not.toBeInTheDocument();
    await waitFor(() => expect(provider.listening()).toBe(true));
    provider.change({ complete: true });
    await user.type(screen.getByLabelText('Name on card'), 'Ada Lovelace');
    await user.click(screen.getByRole('button', { name: 'Replace' }));

    await waitFor(() => expect(client.replaceSecret).toHaveBeenCalledTimes(1));
    expect(client.captureCard).not.toHaveBeenCalled();
    expect(provider.confirm).toHaveBeenCalledWith({ cardholderName: 'Ada Lovelace' });
    const payload = client.replaceSecret.mock.calls[0]?.[0];
    expect(payload).toEqual({ itemId: 'item-1', kind: 'capture', capture: { handle: 'pm_test_123' } });
    expect(JSON.stringify(payload)).not.toContain(PAN);
  });

  it('keeps the plain card fields on the demo backend', () => {
    renderIn({ kind: 'fake' }, <ReplaceSecretDialog item={item} open onOpenChange={() => undefined} />);

    expect(screen.getByLabelText('Card number')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Replace' })).toBeEnabled();
  });
});
