import { Button } from '@/components/ui/button';

import type { useDirectory } from './use-directory';

export function ActivationControls({ directory }: { directory: ReturnType<typeof useDirectory> }) {
  const { state, validate, activate } = directory;
  switch (state.kind) {
    case 'checked':
      if (state.status.lifecycle !== 'Pending') return null;
      return (
        <div className="border-border flex flex-col items-start gap-2 border-t pt-3">
          <p id="validation-cost" className="text-sm">
            Validation sends one short request to the connection’s provider and may incur a charge. Activation is a
            separate step.
          </p>
          <Button type="button" aria-describedby="validation-cost" onClick={validate}>
            Validate connection
          </Button>
        </div>
      );
    case 'validating':
    case 'activating':
      return (
        <p role="status" className="text-sm">
          {state.kind === 'validating' ? 'Validating connection…' : 'Activating connection…'}
        </p>
      );
    case 'validated':
      return (
        <div className="flex flex-col items-start gap-2">
          <p role="status" className="text-sm font-medium">
            Validation succeeded for pending revision {state.receipt.expectedRevision.toString()}.
          </p>
          <p id="activation-window" className="text-sm">
            The receipt is valid for 60 seconds from issuance. The server checks expiry when you activate.
          </p>
          <Button type="button" aria-describedby="activation-window" onClick={activate}>
            Activate connection
          </Button>
        </div>
      );
    case 'validation-unconfirmed':
    case 'activation-unconfirmed': {
      const validating = state.kind === 'validation-unconfirmed';
      return (
        <div className="flex flex-col items-start gap-2">
          <p role="alert" id="activation-retry" className="text-danger-ink text-sm">
            {validating
              ? 'Validation could not be confirmed. Retry the same command to avoid a second provider request.'
              : 'Activation could not be confirmed. Check the connection or retry the same command.'}
          </p>
          <Button
            type="button"
            variant="outline"
            aria-describedby="activation-retry"
            onClick={validating ? validate : activate}
          >
            {validating ? 'Retry validation' : 'Retry activation'}
          </Button>
        </div>
      );
    }
    case 'activated':
      return (
        <div role="status" className="flex flex-col gap-2 text-sm">
          <dl className="flex flex-wrap gap-x-8 gap-y-2">
            <div>
              <dt className="text-muted-foreground text-xs">Lifecycle at activation</dt>
              <dd className="font-medium">Active</dd>
            </div>
            <div>
              <dt className="text-muted-foreground text-xs">Committed revision</dt>
              <dd className="font-mono">{state.revision.toString()}</dd>
            </div>
          </dl>
          <p className="text-muted-foreground">
            Check the connection for its current status. Session readiness is checked separately.
          </p>
        </div>
      );
    default:
      return null;
  }
}
