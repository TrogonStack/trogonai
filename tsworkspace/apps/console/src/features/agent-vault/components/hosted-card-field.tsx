import { useEffect, useRef, useState } from 'react';

import { FieldShell } from '@/components/field';

import type { HostedCardCapture, HostedCardSession } from '../capture/stripe';
import type { CardCaptureHandle } from '../client';

export interface HostedCardController {
  /** Confirms the card in the provider's frame. Rejects when the element is not ready or complete. */
  confirm(cardholderName: string): Promise<CardCaptureHandle>;
}

/**
 * Mounts the provider's hosted card element. The number, expiry and code are typed
 * into the provider's iframe, never into console state.
 */
export function HostedCardField({
  id,
  label,
  capture,
  onController,
  error,
}: {
  id: string;
  label: string;
  capture: HostedCardCapture;
  onController: (controller: HostedCardController | undefined) => void;
  error?: string | undefined;
}) {
  const container = useRef<HTMLDivElement>(null);
  const [loadError, setLoadError] = useState<string>();
  const [fieldError, setFieldError] = useState<string>();
  const controllerRef = useRef(onController);
  controllerRef.current = onController;

  useEffect(() => {
    const element = container.current;
    if (!element) return;
    let cancelled = false;
    let session: HostedCardSession | undefined;
    let complete = false;
    capture.mount(element).then(
      (mounted) => {
        if (cancelled) {
          mounted.destroy();
          return;
        }
        session = mounted;
        mounted.onChange((state) => {
          complete = state.complete;
          setFieldError(state.error);
        });
        controllerRef.current({
          confirm(cardholderName) {
            if (!complete) return Promise.reject(new Error('Enter a complete card to continue.'));
            return mounted.confirm({ cardholderName });
          },
        });
      },
      (reason: unknown) => {
        if (!cancelled) setLoadError(reason instanceof Error ? reason.message : 'The card form could not be loaded.');
      },
    );
    return () => {
      cancelled = true;
      controllerRef.current(undefined);
      session?.destroy();
    };
  }, [capture]);

  const shown = error ?? fieldError ?? loadError;
  return (
    <FieldShell id={id} label={label} error={shown}>
      <div
        id={id}
        ref={container}
        data-testid="hosted-card-element"
        className="border-input min-h-9 rounded-md border px-3 py-2"
      />
    </FieldShell>
  );
}
