import { useState } from 'react';

import { Button } from '@/components/ui/button';
import { Label } from '@/components/ui/label';
import { Textarea } from '@/components/ui/textarea';

import { promptByteLimit, validPrompt, type SessionAnswer } from './directory';

export function SessionControls({
  answer,
  sendPrompt,
}: {
  answer?: SessionAnswer;
  sendPrompt: (prompt: string) => void;
}) {
  const [prompt, setPrompt] = useState('');
  if (answer) {
    return (
      <section
        aria-label="Session response"
        aria-live="polite"
        className="border-border flex flex-col gap-2 border-t pt-3 text-sm"
      >
        <h3 className="font-medium">
          Response from <bdi className="font-mono break-all">{answer.model}</bdi>
        </h3>
        <p className="max-h-80 overflow-auto break-words whitespace-pre-wrap" dir="auto">
          {answer.text}
        </p>
        <p className="text-muted-foreground text-xs">Check the connection again to send another prompt.</p>
      </section>
    );
  }
  const valid = validPrompt(prompt);
  const invalid = !!prompt && !valid;
  return (
    <form
      className="border-border flex flex-col gap-2 border-t pt-3"
      onSubmit={(event) => {
        event.preventDefault();
        if (valid) sendPrompt(prompt);
      }}
    >
      <Label htmlFor="session-prompt">Session prompt</Label>
      <p id="session-cost" className="text-muted-foreground text-sm">
        Sending one prompt requires separate Session access and may incur a provider charge.
      </p>
      <Textarea
        id="session-prompt"
        rows={3}
        className="max-h-64"
        required
        autoComplete="off"
        autoCapitalize="none"
        spellCheck={false}
        aria-invalid={invalid}
        aria-describedby={invalid ? 'session-cost prompt-error' : 'session-cost'}
        value={prompt}
        onChange={(event) => setPrompt(event.currentTarget.value)}
      />
      {invalid ? (
        <p id="prompt-error" role="alert" className="text-danger-ink text-sm">
          Enter a nonblank prompt of up to {promptByteLimit} UTF-8 bytes.
        </p>
      ) : null}
      <Button type="submit" className="self-start" aria-describedby="session-cost" disabled={!valid}>
        Send prompt
      </Button>
    </form>
  );
}
