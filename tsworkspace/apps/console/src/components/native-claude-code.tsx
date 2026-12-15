import { ArrowUpRightIcon, TerminalIcon } from 'lucide-react';

import { buttonVariants } from '@/components/ui/button';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';

export function NativeClaudeCode() {
  return (
    <Card>
      <CardHeader className="flex-wrap">
        <CardTitle className="flex items-center gap-2">
          <TerminalIcon className="size-4" aria-hidden="true" />
          Claude Code on this computer
        </CardTitle>
        <a href="claude-cli://open" rel="noreferrer" className={buttonVariants({ variant: 'outline' })}>
          Open Claude Code <ArrowUpRightIcon aria-hidden="true" />
        </a>
      </CardHeader>
      <CardContent className="flex flex-col gap-2 text-sm">
        <p>
          Use your Claude subscription in a local terminal. Claude Code handles sign-in. Your subscription stays
          separate from TrogonAI Sessions.
        </p>
        <details>
          <summary className="text-primary-ink cursor-pointer font-medium">First time or link not working?</summary>
          <ol className="text-muted-foreground flex list-decimal flex-col gap-1 pt-2 pl-5">
            <li>
              <a
                href="https://code.claude.com/docs/en/setup"
                target="_blank"
                rel="noreferrer"
                className="text-foreground underline underline-offset-4"
              >
                Install Claude Code
              </a>{' '}
              if needed, then run <code>claude</code> in your terminal.
            </li>
            <li>
              Choose your Claude account and finish signing in through Anthropic. Keep sign-in codes in Claude Code.
            </li>
            <li>
              Enter <code>/help</code> in Claude Code to enable launch links. If your device blocks them, keep using the
              terminal.
            </li>
          </ol>
        </details>
      </CardContent>
    </Card>
  );
}
