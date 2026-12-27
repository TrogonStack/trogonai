import { Button } from '@/components/ui/button';

export interface ExternalMessage {
  originUrl?: string;
  copyUrl?: string;
}

export type ExternalDelivery =
  | { kind: 'unavailable' }
  | { kind: 'ready'; threadUrl: string | undefined; messages: ReadonlyMap<string, ExternalMessage> };

const slackPath = /^\/archives\/[CG][A-Z0-9]{1,31}\/p\d{7,22}$/;

// Only a plain Slack archive link is shown; anything else in a record is treated as absent.
export function slackLink(raw: unknown): string | undefined {
  if (typeof raw !== 'string') return undefined;
  let url: URL;
  try {
    url = new URL(raw);
  } catch {
    return undefined;
  }
  if (
    url.protocol !== 'https:' ||
    url.hostname !== 'app.slack.com' ||
    url.port ||
    url.username ||
    url.password ||
    url.search ||
    url.hash ||
    !slackPath.test(url.pathname)
  ) {
    return undefined;
  }
  return url.href;
}

export function readExternalDelivery(threadId: string, body: unknown): ExternalDelivery {
  const records = body as { threadId?: unknown; origin?: { url?: unknown } | null; messages?: unknown } | null;
  if (!records || records.threadId !== threadId) return { kind: 'unavailable' };
  const messages = new Map<string, ExternalMessage>();
  for (const entry of Array.isArray(records.messages) ? records.messages : []) {
    const message = entry as { id?: unknown; originUrl?: unknown; copyUrl?: unknown } | null;
    if (typeof message?.id !== 'string') continue;
    messages.set(message.id, { originUrl: slackLink(message.originUrl), copyUrl: slackLink(message.copyUrl) });
  }
  return { kind: 'ready', threadUrl: slackLink(records.origin?.url), messages };
}

function SlackLink({ href, children }: { href: string; children: string }) {
  return (
    <a href={href} target="_blank" rel="noopener noreferrer" className="text-primary underline">
      {children}
    </a>
  );
}

export function ExternalDeliveryPanel({
  delivery,
  refreshing,
  onRefresh,
}: {
  delivery: ExternalDelivery | undefined;
  refreshing: boolean;
  onRefresh: () => void;
}) {
  return (
    <section aria-label="External delivery" className="flex flex-wrap items-center gap-3 text-[13px]">
      <Button type="button" size="xs" variant="outline" disabled={refreshing} onClick={onRefresh}>
        Refresh external delivery
      </Button>
      {!delivery ? (
        <p className="text-muted-foreground">Loading external delivery…</p>
      ) : delivery.kind === 'unavailable' ? (
        <p className="text-muted-foreground">External delivery unavailable.</p>
      ) : delivery.threadUrl ? (
        <SlackLink href={delivery.threadUrl}>Open Slack thread</SlackLink>
      ) : (
        <p className="text-muted-foreground">No external thread linked.</p>
      )}
    </section>
  );
}

// Per-message status, shown only once the thread is linked to a Slack thread.
export function MessageDelivery({ record }: { record: ExternalMessage | undefined }) {
  const status = record?.originUrl
    ? { label: 'Imported from Slack', href: record.originUrl }
    : record?.copyUrl
      ? { label: 'Delivered', href: record.copyUrl }
      : undefined;
  return (
    <div className="text-muted-foreground flex items-center gap-2 text-xs">
      <p>{status?.label ?? 'No delivery recorded'}</p>
      {status ? <SlackLink href={status.href}>View in Slack</SlackLink> : null}
    </div>
  );
}
