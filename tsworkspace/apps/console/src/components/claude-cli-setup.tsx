import { TerminalIcon } from 'lucide-react';
import { useId, useState } from 'react';

import { CopyButton } from '@/components/copy-button';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';

const startRelay = 'trogon-provider-gateway serve-claude --port 8318';
const startClaude = 'ANTHROPIC_BASE_URL=http://127.0.0.1:8318 claude';

function profilePrefix(name: string | undefined) {
  if (name === undefined) return '';
  if (/^[a-z][a-z0-9_-]{0,47}$/.test(name)) return `CLAUDE_CONFIG_DIR="$HOME/.claude-${name}" `;
}

function Command({ label, command }: { label: string; command: string }) {
  return (
    <div className="border-border bg-muted/50 flex items-center gap-2 rounded-lg border px-2 py-1.5">
      <CopyButton key={command} label={label} value={command} />
      <code className="min-w-0 text-xs break-all select-all">{command}</code>
    </div>
  );
}

export function ClaudeCliSetup() {
  const [named, setNamed] = useState(false);
  const [name, setName] = useState('work');
  const id = useId();
  const prefix = profilePrefix(named ? name : undefined);
  return (
    <Card>
      <CardHeader className="flex-wrap">
        <CardTitle className="flex items-center gap-2">
          <TerminalIcon className="size-4" aria-hidden="true" />
          Claude subscription
        </CardTitle>
        <a
          href="https://code.claude.com/docs/en/llm-gateway#subscriptions-and-gateways"
          target="_blank"
          rel="noreferrer"
          className="text-muted-foreground text-xs underline underline-offset-4"
        >
          Claude subscription guide
        </a>
      </CardHeader>
      <CardContent className="flex flex-col gap-3 text-sm">
        <p>
          Claude Code handles sign-in and refresh. TrogonAI forwards requests to Anthropic. Managed Sessions cannot use
          this local profile.
        </p>
        <div className="flex flex-wrap items-center gap-2">
          <label className="flex cursor-pointer items-center gap-2">
            <input type="checkbox" checked={named} onChange={(event) => setNamed(event.currentTarget.checked)} />
            Use a named Claude profile
          </label>
          {named ? (
            <>
              <Label htmlFor={id}>Profile name</Label>
              <Input
                id={id}
                className="w-40"
                autoComplete="off"
                autoCapitalize="none"
                spellCheck={false}
                value={name}
                onChange={(event) => setName(event.currentTarget.value)}
                aria-invalid={prefix === undefined}
                aria-describedby={prefix === undefined ? `${id}-error` : undefined}
              />
            </>
          ) : null}
        </div>
        {prefix === undefined ? (
          <p role="alert" id={`${id}-error`} className="text-danger-ink">
            Start with a lowercase letter. Use up to 48 lowercase letters, digits, hyphens or underscores.
          </p>
        ) : (
          <>
            <div className="flex flex-col gap-1">
              <p>Sign in through your browser once per profile, then check the account.</p>
              <Command label="Claude sign-in command" command={`${prefix}claude auth login --claudeai`} />
              <Command label="Claude status command" command={`${prefix}claude auth status --text`} />
            </div>
            <div className="flex flex-col gap-1">
              <p>Start the local relay and leave it running.</p>
              <Command label="relay command" command={startRelay} />
            </div>
            <div className="flex flex-col gap-1">
              <p>Once the relay starts, run Claude Code in another Bash or Zsh terminal on this computer.</p>
              <Command label="Claude Code command" command={`${prefix}${startClaude}`} />
            </div>
            <p className="text-muted-foreground text-xs">
              Check <code>/status</code> before sending a prompt. Other credentials or managed settings can override
              your subscription.
            </p>
          </>
        )}
      </CardContent>
    </Card>
  );
}
