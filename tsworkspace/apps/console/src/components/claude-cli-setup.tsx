import { TerminalIcon } from 'lucide-react';

import { CopyButton } from '@/components/copy-button';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';

const startRelay = 'trogon-provider-gateway serve-claude --port 8318';
const startClaude = 'ANTHROPIC_BASE_URL=http://127.0.0.1:8318 claude';
const workProfile = 'CLAUDE_CONFIG_DIR="$HOME/.claude-work"';

function Command({ label, command }: { label: string; command: string }) {
  return (
    <div className="border-border bg-muted/50 flex items-center gap-2 rounded-lg border px-2 py-1.5">
      <CopyButton label={label} value={command} />
      <code className="min-w-0 text-xs break-all select-all">{command}</code>
    </div>
  );
}

export function ClaudeCliSetup() {
  return (
    <Card>
      <CardHeader className="flex-wrap">
        <CardTitle className="flex items-center gap-2">
          <TerminalIcon className="size-4" aria-hidden="true" />
          Route Claude Code through TrogonAI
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
          Run <code>claude</code>, sign in with your subscription, then exit. Claude Code manages sign-in and refresh.
          TrogonAI forwards requests to Anthropic.
        </p>
        <div className="flex flex-col gap-1">
          <p>Start the local relay. Continue only if it starts successfully and stays running.</p>
          <Command label="relay command" command={startRelay} />
        </div>
        <div className="flex flex-col gap-1">
          <p>In another terminal on this computer, run Claude Code with Bash or Zsh.</p>
          <Command label="Claude Code command" command={startClaude} />
        </div>
        <p className="text-muted-foreground text-xs">
          Check <code>/status</code> in Claude Code. Other credentials or managed settings can override your
          subscription.
        </p>
        <details>
          <summary className="text-primary-ink cursor-pointer font-medium">Use a different Claude account</summary>
          <div className="flex flex-col gap-2 pt-2">
            <p>
              Each CLI profile has its own login and history. The Console account picker doesn’t switch CLI profiles.
              Sign in once for this example work profile, then exit Claude Code.
            </p>
            <Command label="work profile sign-in command" command={`${workProfile} claude`} />
            <p>Use that profile with the same local relay.</p>
            <Command label="work profile relay command" command={`${workProfile} ${startClaude}`} />
          </div>
        </details>
      </CardContent>
    </Card>
  );
}
