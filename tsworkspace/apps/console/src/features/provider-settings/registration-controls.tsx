import { Button } from '@/components/ui/button';
import { Label } from '@/components/ui/label';
import { Textarea } from '@/components/ui/textarea';

import type { useDirectory } from './use-directory';

export function RegistrationControls({ directory }: { directory: ReturnType<typeof useDirectory> }) {
  const { state, editModel, validModel, canRegister, register } = directory;
  switch (state.kind) {
    case 'loaded': {
      if (directory.provider.providerId === 'bedrock') {
        if (!directory.selectedOption || !canRegister) return null;
        return (
          <div className="border-border flex flex-col items-start gap-2 border-t pt-3">
            <p className="text-sm" id="bedrock-registration">
              Use <bdi className="font-medium">{directory.selectedOption.displayName}</bdi> for{' '}
              <bdi className="font-mono break-all">{state.servedModel}</bdi> in {directory.provider.region}.
            </p>
            <Button type="button" aria-describedby="bedrock-registration" onClick={register}>
              Register connection
            </Button>
          </div>
        );
      }
      if (!state.references.length) return null;
      const invalid = !!state.servedModel && !validModel;
      return (
        <form
          className="border-border flex flex-col gap-2 border-t pt-3"
          onSubmit={(event) => {
            event.preventDefault();
            void register();
          }}
        >
          <Label htmlFor="served-model">Dated OpenAI model</Label>
          <p id="model-help" className="text-muted-foreground text-sm">
            Enter the exact model approved for this project. The server supplies its catalog entry and credential
            binding.
          </p>
          <div className="flex flex-col gap-2 sm:flex-row">
            <Textarea
              id="served-model"
              rows={1}
              className="min-h-8 flex-1 resize-none py-1 font-mono"
              placeholder="gpt-4.1-2025-04-14"
              required
              autoComplete="off"
              autoCapitalize="none"
              spellCheck={false}
              aria-invalid={invalid}
              aria-describedby={invalid ? 'model-help model-error' : 'model-help'}
              value={state.servedModel}
              onChange={(event) => editModel(event.currentTarget.value)}
            />
            <Button type="submit" disabled={!canRegister}>
              Register connection
            </Button>
          </div>
          {invalid ? (
            <p id="model-error" role="alert" className="text-danger-ink text-sm">
              Use an exact model name ending in a valid YYYY-MM-DD date, up to 256 bytes.
            </p>
          ) : null}
        </form>
      );
    }
    case 'registering':
      return (
        <p role="status" className="text-sm">
          Registering connection…
        </p>
      );
    case 'registration-unconfirmed':
      return (
        <>
          <p role="alert" id="registration-retry" className="text-danger-ink text-sm">
            Registration could not be confirmed. Check the connection or retry the same request for{' '}
            <bdi className="font-mono break-all">{state.command.connectionId}</bdi> with model{' '}
            <bdi className="font-mono break-all">{state.command.servedModel}</bdi>.
          </p>
          <Button
            type="button"
            variant="outline"
            className="self-start"
            aria-describedby="registration-retry"
            onClick={register}
          >
            Retry registration
          </Button>
        </>
      );
    case 'registered':
      return (
        <div role="status" className="flex flex-col gap-2 text-sm">
          <p>
            Registration confirmed for <bdi className="font-mono break-all">{state.receipt.servedModel}</bdi>.
          </p>
          <dl className="flex flex-wrap gap-x-8 gap-y-2">
            <div>
              <dt className="text-muted-foreground text-xs">Lifecycle at registration</dt>
              <dd className="font-medium">Pending</dd>
            </div>
            <div>
              <dt className="text-muted-foreground text-xs">Committed revision</dt>
              <dd className="font-mono">{state.receipt.revision.toString()}</dd>
            </div>
            <div className="min-w-0">
              <dt className="text-muted-foreground text-xs">Binding ID</dt>
              <dd className="font-mono break-all">
                <bdi>{state.receipt.bindingId}</bdi>
              </dd>
            </div>
          </dl>
          <p className="text-muted-foreground">
            Check the connection for its current status. It may have changed since registration.
          </p>
        </div>
      );
    default:
      return null;
  }
}
