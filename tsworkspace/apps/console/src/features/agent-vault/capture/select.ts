import type { CardCaptureMode } from './context';
import { createStripeCardCapture, type StripeLoader } from './stripe';

/**
 * Only the real service needs a hosted element: the demo backend keeps its
 * plain fields whatever the key says.
 */
export function selectCardCaptureMode(
  clientMode: string | undefined,
  publishableKey: string | undefined,
  load?: StripeLoader,
): CardCaptureMode {
  if (clientMode !== 'service') return { kind: 'fake' };
  const key = publishableKey?.trim();
  if (!key) return { kind: 'unconfigured' };
  return { kind: 'hosted', capture: createStripeCardCapture(key, load) };
}
