import type { board } from '@trogonai/proto';

export interface Actor {
  readonly id: string;
  readonly label: string;
  // Empty when the label has no letter or digit.
  readonly initials: string;
  readonly person: boolean;
}

export interface Attention {
  readonly kind: 'blocked' | 'failed' | 'permission' | 'other';
  readonly label: string;
  readonly detail: string;
}

export interface TaskCard {
  readonly threadId: string;
  readonly title: string;
  readonly excerpt: string;
  readonly channel: string;
  readonly worker?: Actor;
  readonly changedAtMs: number;
}

export interface AttentionCard extends TaskCard {
  readonly attention: Attention;
}

export interface Group<Item> {
  readonly items: readonly Item[];
  readonly total: number;
}

export interface ReadyAgent {
  readonly actor: Actor;
  readonly asks: readonly { channel: string; labels: readonly string[] }[];
  readonly seenAtMs: number;
  readonly working: boolean;
}

export interface AgentsView {
  readonly asOfMs: number;
  readonly ready: Group<ReadyAgent>;
  readonly working: Group<TaskCard>;
  readonly attention: Group<AttentionCard>;
  readonly done: Group<TaskCard>;
  readonly queued: number;
  readonly medianTurnaroundMs?: number;
}

export interface ReviewCard {
  readonly issueId: string;
  readonly number: string;
  readonly title: string;
  readonly channel: string;
  readonly assignees: readonly Actor[];
  readonly updatedAtMs: number;
}

const excerptLength = 200;
// Cards show a few lines, so a very long message is never scanned whole.
const scanLength = 4000;

function plainText(markdown: string): string {
  return markdown
    .replace(/^\s*(?:#{1,6}|>|[-*+]|\d+\.)\s+/, '')
    .replace(/!?\[([^\]\n]{0,200})\]\([^)\s]{0,500}\)/g, '$1')
    .replace(/\*\*|`+/g, '')
    .trim();
}

export function messageSummary(message: board.Message | undefined): { title: string; excerpt: string } {
  const lines = (message?.content?.markdown ?? '').slice(0, scanLength).split('\n').map(plainText).filter(Boolean);
  const [title = 'Untitled task', ...rest] = lines;
  const text = rest.join(' ');
  return { title, excerpt: text.length > excerptLength ? `${text.slice(0, excerptLength).trimEnd()}…` : text };
}

export function initialsOf(label: string): string {
  const words = label.split(/[^\p{L}\p{N}]+/u).filter(Boolean);
  const letters = words.slice(0, 2).map((word) => [...word][0]!);
  return letters.join('').toUpperCase();
}

export function actorOf(actor: { id: string; name?: string; workload?: boolean }): Actor {
  const label = actor.name?.trim() || actor.id;
  return {
    id: actor.id,
    label,
    initials: initialsOf(label),
    // An id with a profile is an agent, even when it runs under a person's sign-in.
    person: actor.workload === false && !actor.id.includes('+'),
  };
}

function taskCard(entry: board.TaskListEntry): TaskCard {
  const changedAtMs = Number(entry.stateChangedAtMs);
  return {
    ...messageSummary(entry.root),
    threadId: entry.threadId,
    channel: entry.channel,
    worker: entry.worker?.id ? actorOf(entry.worker) : undefined,
    changedAtMs,
  };
}

function attentionOf(task: board.Task | undefined): Attention {
  const reason = task?.reason?.trim();
  if (task?.state === 'blocked') return { kind: 'blocked', label: 'Blocked', detail: reason || 'No reason given.' };
  if (task?.state === 'failed') return { kind: 'failed', label: 'Failed', detail: reason || 'No reason given.' };
  if (task?.permission) {
    return {
      kind: 'permission',
      label: 'Asks permission',
      detail: task.permission.operation.trim() || 'The agent did not describe the operation.',
    };
  }
  return { kind: 'other', label: 'Needs attention', detail: reason || 'Open the thread for details.' };
}

function group<Item>(tasks: board.TaskGroup | undefined, card: (entry: board.TaskListEntry) => Item): Group<Item> {
  return { items: (tasks?.tasks ?? []).map(card), total: Number(tasks?.total ?? 0n) };
}

// Board lists an agent once per channel it asked in, while the page counts agents.
function readyAgents(response: board.BoardAgents): Group<ReadyAgent> {
  const working = new Set(response.working?.tasks.map((entry) => entry.worker?.id));
  const agents = new Map<string, ReadyAgent>();
  for (const { actor, channel, labels, seenAtMs } of response.available) {
    if (!actor) continue;
    const known = agents.get(actor.id);
    const ask = {
      channel,
      labels: Object.entries(labels).map(([key, value]) => (value ? `${key}=${value}` : key)),
    };
    agents.set(actor.id, {
      actor: known?.actor ?? actorOf(actor),
      asks: [...(known?.asks ?? []), ask],
      seenAtMs: Math.max(known?.seenAtMs ?? 0, Number(seenAtMs)),
      working: working.has(actor.id),
    });
  }
  return { items: [...agents.values()], total: agents.size };
}

export function agentsViewOf(response: board.BoardAgents): AgentsView {
  return {
    asOfMs: Number(response.asOfMs),
    ready: readyAgents(response),
    working: group(response.working, taskCard),
    attention: group(response.attention, (entry) => ({ ...taskCard(entry), attention: attentionOf(entry.task) })),
    done: group(response.done, taskCard),
    queued: Number(response.queuedTotal),
    medianTurnaroundMs: response.medianTurnaroundMs === undefined ? undefined : Number(response.medianTurnaroundMs),
  };
}

export function reviewOf(column: board.IssueColumn | undefined): Group<ReviewCard> {
  return {
    items: (column?.issues ?? []).map((issue) => ({
      issueId: issue.id,
      number: String(issue.number),
      title: issue.title,
      channel: issue.channel,
      assignees: issue.assignees.map((id) => actorOf({ id })),
      updatedAtMs: Number(issue.updatedAtMs),
    })),
    total: Number(column?.total ?? 0n),
  };
}

export function formatElapsed(milliseconds: number): string {
  const seconds = Math.max(0, Math.floor(milliseconds / 1000));
  const units = [
    [Math.floor(seconds / 86_400), 'd'],
    [Math.floor(seconds / 3600) % 24, 'h'],
    [Math.floor(seconds / 60) % 60, 'm'],
    [seconds % 60, 's'],
  ] as const;
  const first = units.findIndex(([value]) => value > 0);
  if (first < 0) return '0s';
  return units
    .slice(first, first + 2)
    .filter(([value]) => value > 0)
    .map(([value, unit]) => `${value}${unit}`)
    .join(' ');
}

export function formatAgo(milliseconds: number): string {
  if (milliseconds < 1000) return 'just now';
  return `${formatElapsed(milliseconds).split(' ')[0]} ago`;
}
