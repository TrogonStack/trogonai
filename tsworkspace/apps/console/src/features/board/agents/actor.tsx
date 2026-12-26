import { BotIcon, UserRoundIcon } from 'lucide-react';
import type { CSSProperties } from 'react';

import type { Actor } from './model';

function hueOf(id: string): number {
  let hash = 0;
  for (const character of id) hash = (hash * 31 + character.codePointAt(0)!) % 360;
  return hash;
}

// The name beside it carries the meaning, so this is hidden from assistive technology. It never loads the avatar
// address of a profile, because whoever hosts that image would learn the address of everyone who opens the page.
export function ActorAvatar({ actor }: { actor: Actor }) {
  const Icon = actor.person ? UserRoundIcon : BotIcon;
  return (
    <span
      aria-hidden="true"
      style={{ '--avatar-hue': hueOf(actor.id) } as CSSProperties}
      className="avatar-tint inline-flex size-7 shrink-0 items-center justify-center rounded-full font-mono text-[11px] font-bold select-none"
    >
      {actor.initials || <Icon className="size-4" />}
    </span>
  );
}

export function ActorLine({ actor, detail }: { actor: Actor | undefined; detail: string }) {
  return (
    <div className="flex min-w-0 items-center gap-2">
      {actor ? <ActorAvatar actor={actor} /> : null}
      <div className="flex min-w-0 flex-col">
        <span className="truncate text-[13px] font-medium" title={actor?.id}>
          {actor?.label ?? 'Never claimed'}
          {actor?.person ? <span className="text-muted-foreground font-normal"> (person)</span> : null}
        </span>
        <span className="text-muted-foreground truncate text-xs" title={detail}>
          {detail}
        </span>
      </div>
    </div>
  );
}
