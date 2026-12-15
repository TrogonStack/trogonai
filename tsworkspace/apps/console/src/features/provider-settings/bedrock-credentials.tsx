import { KeyRoundIcon } from 'lucide-react';

import { Button } from '@/components/ui/button';
import { Card, CardContent, CardFooter, CardHeader, CardTitle } from '@/components/ui/card';

import type { useDirectory } from './use-directory';

export function BedrockCredentials({ directory }: { directory: ReturnType<typeof useDirectory> }) {
  const { state, canEnroll, enroll, selectCredential } = directory;
  if (state.kind === 'enrolling')
    return (
      <p role="status" className="text-sm">
        Checking enrollment…
      </p>
    );
  if (state.kind === 'enrollment-failed') {
    return (
      <p role="alert" className="text-danger-ink text-sm">
        {state.message} Select Find credentials to refresh.
      </p>
    );
  }
  if (state.kind !== 'loaded') return null;
  return (
    <Card>
      <CardHeader>
        <CardTitle>Approved Bedrock credentials</CardTitle>
      </CardHeader>
      {state.options.length ? (
        <fieldset>
          <legend className="text-muted-foreground px-4 text-sm">
            Choose a credential and its approved model for this region.
          </legend>
          <ul className="divide-border divide-y">
            {state.options.map(({ secretRef, displayName, connectionId, servedModel }) => (
              <li key={secretRef}>
                <label className="flex cursor-pointer flex-wrap items-center gap-3 p-4 text-sm">
                  <input
                    type="radio"
                    name="bedrock-credential"
                    autoComplete="off"
                    className="accent-primary size-4 shrink-0"
                    checked={state.selected === secretRef}
                    onChange={() => selectCredential(secretRef)}
                  />
                  <span className="flex min-w-0 flex-1 flex-col gap-1">
                    <bdi className="font-medium break-words">{displayName}</bdi>
                    <code className="text-muted-foreground text-xs break-all">{servedModel}</code>
                    <span className="text-muted-foreground text-xs">
                      Connection <bdi className="font-mono break-all">{connectionId}</bdi>
                    </span>
                  </span>
                  <span className="text-muted-foreground text-xs">
                    {state.references.includes(secretRef) ? 'Enrolled' : 'Needs enrollment'}
                  </span>
                </label>
              </li>
            ))}
          </ul>
        </fieldset>
      ) : (
        <CardContent className="text-muted-foreground text-sm">
          No approved Bedrock credentials for this project and region. Ask an administrator to place the API key in
          custody and approve a connection for this model.
        </CardContent>
      )}
      {state.notice ? (
        <CardFooter role="status" className="text-sm">
          {state.notice}
        </CardFooter>
      ) : null}
      {canEnroll ? (
        <CardFooter>
          <Button type="button" onClick={enroll}>
            <KeyRoundIcon />
            Enroll credential
          </Button>
        </CardFooter>
      ) : null}
    </Card>
  );
}
