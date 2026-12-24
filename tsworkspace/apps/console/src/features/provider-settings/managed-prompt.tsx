import { useState } from 'react';

import { Button } from '@/components/ui/button';
import { Label } from '@/components/ui/label';
import { Textarea } from '@/components/ui/textarea';

import { promptAuthErrors, type PlanAnswer } from './chatgpt-plan';
import { promptByteLimit } from './directory';
import { RequestTraces } from './optional-panels';
import { validGatewayPrompt } from './personal-account';

const failures = {
  ...promptAuthErrors,
  reconnect: 'Reconnect the provider account to restore access.',
  unavailable: 'The LLM Gateway could not complete the request. Check the gateway connection.',
  rejected: 'The LLM Gateway declined this request. Check the account and model permissions.',
  invalid: 'The LLM Gateway returned an invalid response.',
  incomplete: 'The response did not finish. This request may count toward your usage limits.',
  busy: 'Another request is in progress. Wait for it to finish.',
  quota: 'The provider reported insufficient credits or quota. Check your plan balance.',
  'usage-limit': 'The provider reported a usage limit. Check when your allowance resets.',
  'rate-limit': 'The request was rate limited. Try again later.',
  'payment-required': 'The provider requires payment. Check your billing settings.',
};

type Props = { model: string; answer?: PlanAnswer; sendPrompt: (prompt: string) => void };

export function ManagedPrompt({ model, answer, sendPrompt }: Props) {
  const [prompt, setPrompt] = useState('Reply with the word ready.');
  const valid = validGatewayPrompt(prompt);
  const invalid = !!prompt && !valid;

  if (answer) {
    return (
      <section aria-label="LLM Gateway response" aria-live="polite" className="flex flex-col gap-2 border-t pt-3">
        {'error' in answer ? (
          <p role="alert" className="text-danger-ink">
            {failures[answer.error]}
          </p>
        ) : (
          <>
            <h3 className="font-medium">
              {answer.modelSource === 'requested' ? 'Requested model' : 'Response from'}{' '}
              <bdi className="font-mono break-all">{answer.model}</bdi>
            </h3>
            <p className="max-h-80 overflow-auto break-words whitespace-pre-wrap" dir="auto">
              {answer.text ?? 'Request completed without text output.'}
            </p>
          </>
        )}
        {answer.trace && <RequestTraces traces={[answer.trace]} />}
        <p className="text-muted-foreground text-xs">Select Check again to send another test prompt.</p>
      </section>
    );
  }
  return (
    <form
      className="flex flex-col gap-2 border-t pt-3"
      onSubmit={(event) => {
        event.preventDefault();
        if (valid) sendPrompt(prompt);
      }}
    >
      <p>
        LLM Gateway · <bdi className="font-mono break-all">{model}</bdi>
      </p>
      <Label htmlFor="gateway-prompt">Test prompt</Label>
      <Textarea
        id="gateway-prompt"
        rows={3}
        required
        autoComplete="off"
        spellCheck={false}
        maxLength={2000}
        aria-invalid={invalid}
        aria-describedby={invalid ? 'gateway-cost gateway-error' : 'gateway-cost'}
        value={prompt}
        onChange={(event) => setPrompt(event.currentTarget.value)}
      />
      {invalid && (
        <p id="gateway-error" role="alert" className="text-danger-ink">
          Enter a nonblank prompt of up to 2,000 characters and {promptByteLimit} UTF-8 bytes.
        </p>
      )}
      <p id="gateway-cost" className="text-muted-foreground text-xs">
        This sends one request through the LLM Gateway and may count toward your provider’s usage limits.
      </p>
      <Button type="submit" className="self-start" aria-describedby="gateway-cost" disabled={!valid}>
        Send test prompt
      </Button>
    </form>
  );
}
