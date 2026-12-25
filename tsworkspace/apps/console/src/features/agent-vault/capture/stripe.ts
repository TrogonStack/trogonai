import { loadStripe, type Stripe, type StripeCardElement } from '@stripe/stripe-js';

import type { CardCaptureHandle } from '../client';

/** What the console needs from the hosted card element. The card number never crosses this boundary. */
export interface HostedCardSession {
  /** Whether the provider's element reports a complete, valid card. */
  onChange(listener: (state: { complete: boolean; error?: string | undefined }) => void): void;
  /** Confirms the card inside the provider's frame and returns only the resulting handle. */
  confirm(details: { cardholderName: string }): Promise<CardCaptureHandle>;
  destroy(): void;
}

export interface HostedCardCapture {
  mount(container: HTMLElement): Promise<HostedCardSession>;
}

export type StripeLoader = (publishableKey: string) => Promise<Stripe | null>;

/** The hosted card element, loaded through the provider's official loader. */
export function createStripeCardCapture(publishableKey: string, load: StripeLoader = loadStripe): HostedCardCapture {
  return {
    async mount(container) {
      const stripe = await load(publishableKey);
      if (!stripe) throw new Error('The card capture provider could not be loaded.');
      const card: StripeCardElement = stripe.elements().create('card', { hidePostalCode: true });
      card.mount(container);
      return {
        onChange(listener) {
          card.on('change', (event) => listener({ complete: event.complete, error: event.error?.message }));
        },
        async confirm({ cardholderName }) {
          const result = await stripe.createPaymentMethod({
            type: 'card',
            card,
            billing_details: { name: cardholderName },
          });
          if (result.error) throw new Error(result.error.message ?? 'The card was declined by the provider.');
          return { handle: result.paymentMethod.id };
        },
        destroy() {
          card.destroy();
        },
      };
    },
  };
}
