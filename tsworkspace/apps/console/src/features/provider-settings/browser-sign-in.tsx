import type { ReactNode } from 'react';

import { ProviderAvatar } from '@/components/provider-avatar';
import { DialogContent, DialogDescription, DialogHeader, DialogTitle } from '@/components/ui/dialog';

export function BrowserSignIn({
  provider,
  children,
  callback,
  status,
}: {
  provider: string;
  children: ReactNode;
  callback: ReactNode;
  status: ReactNode;
}) {
  return (
    <DialogContent className="max-h-[90dvh] gap-5 overflow-auto rounded-2xl p-6 sm:max-w-lg">
      <DialogHeader className="flex-row items-center gap-3 pr-7">
        <ProviderAvatar providerId={provider.toLowerCase()} name={provider} size="lg" />
        <div className="flex min-w-0 flex-col gap-1">
          <DialogTitle className="break-words">{provider} OAuth</DialogTitle>
          <DialogDescription className="font-mono text-xs">Browser sign-in</DialogDescription>
        </div>
      </DialogHeader>
      <ol className="flex min-w-0 flex-col gap-5">
        <li className="relative flex min-w-0 gap-3 after:absolute after:top-7 after:bottom-[-16px] after:left-3 after:border-l">
          <span
            aria-hidden="true"
            className="grid size-6 shrink-0 place-items-center rounded-full border font-mono text-xs"
          >
            1
          </span>
          <div className="flex min-w-0 flex-col gap-3">{children}</div>
        </li>
        <li className="flex min-w-0 gap-3">
          <span
            aria-hidden="true"
            className="grid size-6 shrink-0 place-items-center rounded-full border font-mono text-xs"
          >
            2
          </span>
          {callback}
        </li>
      </ol>
      <div className="bg-muted/60 -mx-6 -mb-6 flex flex-wrap items-center gap-3 border-t px-6 py-4 text-xs">
        {status}
      </div>
    </DialogContent>
  );
}
