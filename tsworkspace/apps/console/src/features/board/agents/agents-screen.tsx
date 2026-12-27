import { Link } from '@tanstack/react-router';
import {
  BanIcon,
  CheckIcon,
  CircleAlertIcon,
  CircleXIcon,
  EyeIcon,
  HandIcon,
  LoaderIcon,
  RefreshCwIcon,
  ShieldQuestionIcon,
  type LucideIcon,
} from 'lucide-react';
import { createContext, useContext, type ReactNode } from 'react';

import { FaultAlert } from '@/components/fault-alert';
import { PageHeader } from '@/components/page-header';
import { Button } from '@/components/ui/button';
import { Card } from '@/components/ui/card';
import { Skeleton } from '@/components/ui/skeleton';

import { ActorAvatar, ActorLine } from './actor';
import { CardStatus, CardTitle, AgentsCard, AgentsColumn } from './agents-column';
import { serverNow, useLocalNow, type ServerClock } from './clock';
import {
  formatAgo,
  formatElapsed,
  type Attention,
  type AttentionCard,
  type AgentsView,
  type ReadyAgent,
  type ReviewCard,
  type TaskCard,
} from './model';
import { useAgentsQuery, useAgentsUpdates, useReviewQuery, type Source } from './queries';

// Three missed polls: by then something is wrong even when no request has failed, such as a lost network.
const staleMs = 45_000;

const attentionIcons: Record<Attention['kind'], LucideIcon> = {
  blocked: BanIcon,
  failed: CircleXIcon,
  permission: ShieldQuestionIcon,
  other: CircleAlertIcon,
};

const AgentsClock = createContext<ServerClock | undefined>(undefined);

// Without an answer to take the server's time from, only the date itself is certain.
function Since({ sinceMs, format }: { sinceMs: number; format: (elapsedMs: number) => string }) {
  const clock = useContext(AgentsClock);
  const now = useLocalNow();
  const since = new Date(sinceMs);
  return (
    <time dateTime={since.toISOString()}>
      {clock ? format(serverNow(clock, now) - sinceMs) : since.toLocaleString()}
    </time>
  );
}

function ThreadTitle({ boardId, card }: { boardId: string; card: TaskCard }) {
  return (
    <CardTitle>
      <Link to="/boards/$boardId/channels" params={{ boardId }} search={{ view: 'tasks', thread: card.threadId }}>
        {card.title}
      </Link>
    </CardTitle>
  );
}

function Excerpt({ children }: { children: string }) {
  return children ? <p className="text-muted-foreground line-clamp-2 text-xs wrap-anywhere">{children}</p> : null;
}

function ReadyItem({ agent }: { agent: ReadyAgent }) {
  const asks = agent.asks.map(({ channel, labels }) => [channel, ...labels].join(' · ')).join(', ');
  return (
    <AgentsCard tone="neutral">
      <ActorLine actor={agent.actor} detail={asks} />
      <CardStatus tone="neutral" icon={HandIcon}>
        Asked for work <Since sinceMs={agent.seenAtMs} format={formatAgo} />
      </CardStatus>
      {agent.working ? (
        <CardStatus tone="info" icon={LoaderIcon}>
          Also working on a task
        </CardStatus>
      ) : null}
    </AgentsCard>
  );
}

function WorkingItem({ boardId, card }: { boardId: string; card: TaskCard }) {
  return (
    <AgentsCard tone="info">
      <ThreadTitle boardId={boardId} card={card} />
      <Excerpt>{card.excerpt}</Excerpt>
      <CardStatus tone="info" icon={LoaderIcon}>
        Working for <Since sinceMs={card.changedAtMs} format={formatElapsed} />
      </CardStatus>
      <ActorLine actor={card.worker} detail={card.channel} />
    </AgentsCard>
  );
}

function AttentionItem({ boardId, card }: { boardId: string; card: AttentionCard }) {
  const { kind, label, detail } = card.attention;
  const changed = <Since sinceMs={card.changedAtMs} format={formatAgo} />;
  const settled = kind === 'blocked' || kind === 'failed';
  return (
    <AgentsCard tone="danger">
      <ThreadTitle boardId={boardId} card={card} />
      <div className="flex flex-col gap-1">
        <CardStatus tone="danger" icon={attentionIcons[kind]}>
          {label} {settled ? changed : null}
        </CardStatus>
        <p className="line-clamp-4 text-xs wrap-anywhere" title={detail}>
          {detail}
        </p>
      </div>
      {/* Board records when the task was claimed, not when its agent asked. */}
      {settled ? null : <p className="text-muted-foreground text-xs">Claimed {changed}</p>}
      <ActorLine actor={card.worker} detail={card.channel} />
    </AgentsCard>
  );
}

function DoneItem({ boardId, card }: { boardId: string; card: TaskCard }) {
  return (
    <AgentsCard tone="success">
      <ThreadTitle boardId={boardId} card={card} />
      <Excerpt>{card.excerpt}</Excerpt>
      <CardStatus tone="success" icon={CheckIcon}>
        Done <Since sinceMs={card.changedAtMs} format={formatAgo} />
      </CardStatus>
      <ActorLine actor={card.worker} detail={card.channel} />
    </AgentsCard>
  );
}

function ReviewItem({ boardId, card }: { boardId: string; card: ReviewCard }) {
  const [first] = card.assignees;
  return (
    <AgentsCard tone="warning">
      <CardTitle>
        <Link to="/boards/$boardId/issues/$issueId" params={{ boardId, issueId: card.issueId }}>
          #{card.number} {card.title}
        </Link>
      </CardTitle>
      <CardStatus tone="warning" icon={EyeIcon}>
        Updated <Since sinceMs={card.updatedAtMs} format={formatAgo} />
      </CardStatus>
      <div className="flex min-w-0 items-center gap-2">
        {first ? <ActorAvatar actor={first} /> : null}
        <div className="flex min-w-0 flex-col">
          <span className="truncate text-[13px] font-medium">
            {card.assignees.map((assignee) => assignee.label).join(', ') || 'Unassigned'}
          </span>
          <span className="text-muted-foreground truncate text-xs">{card.channel}</span>
        </div>
      </div>
    </AgentsCard>
  );
}

function StatTile({ label, caption, children }: { label: string; caption: string; children: ReactNode }) {
  return (
    <div className="bg-card flex min-w-0 flex-col gap-1 px-4 py-3 first:col-span-2 @2xl:first:col-span-1">
      <dt className="text-muted-foreground text-xs font-medium">{label}</dt>
      <dd className="font-mono text-xl font-semibold tabular-nums">{children}</dd>
      <dd className="text-muted-foreground text-[11px]">{caption}</dd>
    </div>
  );
}

function Stats({ view, failed }: { view: AgentsView | undefined; failed: boolean }) {
  const value = (read: (view: AgentsView) => ReactNode) =>
    view ? (
      read(view)
    ) : failed ? (
      <span className="text-muted-foreground text-sm">Not available</span>
    ) : (
      <Skeleton className="h-7 w-12" />
    );
  return (
    <Card>
      <dl aria-label="Agents summary" className="bg-border grid grid-cols-2 gap-px @2xl:grid-cols-5">
        <StatTile label="Done today" caption="Since your midnight">
          {value((loaded) => loaded.done.total)}
        </StatTile>
        <StatTile label="Median turnaround" caption="First claim to done, today">
          {value((loaded) =>
            loaded.medianTurnaroundMs === undefined ? (
              <span className="text-muted-foreground text-sm">No median yet</span>
            ) : (
              formatElapsed(loaded.medianTurnaroundMs)
            ),
          )}
        </StatTile>
        <StatTile label="Working" caption="Tasks under a live claim">
          {value((loaded) => loaded.working.total)}
        </StatTile>
        <StatTile label="Needs attention" caption="Blocked, failed or asking">
          {value((loaded) => loaded.attention.total)}
        </StatTile>
        <StatTile label="Queued" caption="Not claimed by anyone">
          {value((loaded) => loaded.queued)}
        </StatTile>
      </dl>
    </Card>
  );
}

// Says what is wrong with one source. The rest of the page keeps showing whatever else it has.
function SourceNotice({ source, name }: { source: Source<unknown>; name: string }) {
  const now = useLocalNow();
  if (source.data === undefined) {
    if (source.error) return <FaultAlert error={source.error} title={`Could not load ${name}`} />;
    return (
      <p role="status" className="sr-only">
        Loading {name}...
      </p>
    );
  }
  if (!source.error && now - source.updatedAtMs < staleMs) return null;
  const reason = source.error instanceof Error ? ` ${source.error.message}` : '';
  return (
    <p role="status" className="border-warning/40 bg-warning-soft text-warning-ink rounded-lg border p-3 text-[13px]">
      Could not refresh {name}. Showing what was read at {new Date(source.updatedAtMs).toLocaleTimeString()}.{reason}
    </p>
  );
}

function UpdatedAgo({ updatedAtMs }: { updatedAtMs: number }) {
  const now = useLocalNow();
  return <span className="text-muted-foreground text-xs">Updated {formatAgo(now - updatedAtMs)}</span>;
}

export function AgentsScreen({ boardId }: { boardId: string }) {
  const agents = useAgentsQuery(boardId);
  const review = useReviewQuery(boardId);
  const refresh = useAgentsUpdates(boardId);
  const view = agents.data;
  const failed = Boolean(agents.error);
  const clock = view ? { asOfMs: view.asOfMs, receivedAtMs: agents.updatedAtMs } : undefined;
  return (
    <div className="flex flex-col gap-5">
      <PageHeader
        eyebrow="Board"
        title="Agents"
        actions={
          <>
            {view ? <UpdatedAgo updatedAtMs={agents.updatedAtMs} /> : null}
            <Button type="button" variant="outline" size="sm" onClick={() => void refresh()}>
              <RefreshCwIcon aria-hidden="true" />
              Refresh
            </Button>
          </>
        }
      />
      <SourceNotice source={agents} name="the agents" />
      <SourceNotice source={review} name="issues in review" />
      <div className="@container flex flex-col gap-5">
        <Stats view={view} failed={failed} />
        <AgentsClock value={clock}>
          <div className="grid items-start gap-x-3 gap-y-6 @xl:grid-cols-2 @3xl:grid-cols-3 @5xl:grid-cols-5">
            <AgentsColumn
              title="Ready"
              tone="neutral"
              group={view?.ready}
              failed={failed}
              empty="No agent is asking for work."
            >
              {(agent) => <ReadyItem key={agent.actor.id} agent={agent} />}
            </AgentsColumn>
            <AgentsColumn
              title="In progress"
              tone="info"
              group={view?.working}
              failed={failed}
              empty="Nothing is being worked on."
            >
              {(card) => <WorkingItem key={card.threadId} boardId={boardId} card={card} />}
            </AgentsColumn>
            <AgentsColumn
              title="Needs attention"
              tone="danger"
              group={view?.attention}
              failed={failed}
              empty="Nothing needs attention."
            >
              {(card) => <AttentionItem key={card.threadId} boardId={boardId} card={card} />}
            </AgentsColumn>
            <AgentsColumn
              title="In review"
              tone="warning"
              group={review.data}
              failed={Boolean(review.error)}
              empty="No issue is in review."
            >
              {(card) => <ReviewItem key={card.issueId} boardId={boardId} card={card} />}
            </AgentsColumn>
            <AgentsColumn
              title="Done today"
              tone="success"
              group={view?.done}
              failed={failed}
              empty="Nothing finished yet today."
            >
              {(card) => <DoneItem key={card.threadId} boardId={boardId} card={card} />}
            </AgentsColumn>
          </div>
        </AgentsClock>
      </div>
    </div>
  );
}
