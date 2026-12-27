import { createContext, useContext, type ReactNode } from 'react';

import type { HostedCardCapture } from './stripe';

/**
 * How the console captures a card.
 * - `hosted`: the provider's element in its own frame; only a handle leaves it.
 * - `fake`: the in-memory demo backend, with plain fields.
 * - `unconfigured`: the real service without a publishable key; capture is refused with a message.
 */
export type CardCaptureMode =
  | { readonly kind: 'hosted'; readonly capture: HostedCardCapture }
  | { readonly kind: 'fake' }
  | { readonly kind: 'unconfigured' };

const CardCaptureContext = createContext<CardCaptureMode>({ kind: 'fake' });

export function CardCaptureProvider({ mode, children }: { mode: CardCaptureMode; children: ReactNode }) {
  return <CardCaptureContext value={mode}>{children}</CardCaptureContext>;
}

export function useCardCaptureMode(): CardCaptureMode {
  return useContext(CardCaptureContext);
}
