import { MessagesSquareIcon } from 'lucide-react';
import { useMemo } from 'react';

import { Badge } from '@/components/ui/badge';

import type { ChannelSnapshot } from './channel-client';

/**
 * Compact channel activity for one graph focus on the reader's current page.
 * Matching uses the Rust channel principal `agent:{opaque}` literally, including
 * when the opaque ID already starts with `agent:`. Authorship is observation
 * only; this node never implies channel membership.
 */
export function MemberChannelFlow({
  focus,
  channelId,
  snapshot,
  onOpen,
}: {
  focus: string;
  channelId: string;
  snapshot: ChannelSnapshot;
  onOpen: () => void;
}) {
  const counts = useMemo(() => {
    if (!snapshot.joined || !focus.trim()) return undefined;
    // Host always prefixes the opaque agent ID; do not strip a leading agent:.
    const principal = `agent:${focus}`;
    let authored = 0;
    let mentioned = 0;
    for (const post of snapshot.posts) {
      if (post.sender === principal) authored += 1;
      if (post.mentions.includes(principal)) mentioned += 1;
    }
    if (!authored && !mentioned) return undefined;
    return { authored, mentioned };
  }, [focus, snapshot]);

  if (!counts) return null;

  const postsLabel = `${counts.authored} post${counts.authored === 1 ? '' : 's'}`;
  const mentionsLabel = `${counts.mentioned} mention${counts.mentioned === 1 ? '' : 's'}`;
  const label = `Open channel ${channelId}, ${postsLabel}, ${mentionsLabel}, on this page`;

  return (
    <button
      type="button"
      aria-label={label}
      onClick={() => onOpen()}
      className="border-border bg-card hover:bg-muted/60 focus-visible:ring-ring grid w-full cursor-pointer gap-1.5 rounded-lg border px-3 py-2 text-left shadow-[inset_0_1px_0_0_var(--highlight)] transition-colors focus-visible:ring-2 focus-visible:outline-none"
    >
      <span className="flex min-w-0 flex-wrap items-center gap-1.5 text-xs">
        <MessagesSquareIcon aria-hidden className="text-primary-ink size-3.5 shrink-0" />
        <bdi className="font-mono wrap-anywhere">{channelId}</bdi>
        <span className="text-muted-foreground">on this page</span>
      </span>
      <span className="flex flex-wrap items-center gap-2">
        <Badge variant="outline">{postsLabel}</Badge>
        <Badge variant="secondary">{mentionsLabel}</Badge>
      </span>
    </button>
  );
}
