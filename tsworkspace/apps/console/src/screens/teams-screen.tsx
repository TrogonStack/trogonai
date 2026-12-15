import { ArrowRightIcon, CheckIcon, LockKeyholeIcon, RotateCcwIcon, WorkflowIcon } from 'lucide-react';
import { useState, type CSSProperties } from 'react';

import { PageHeader } from '@/components/page-header';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Segmented } from '@/components/ui/segmented';
import {
  activity,
  agents,
  conversation,
  presence,
  stages,
  verified,
  type Agent,
  type Stage,
} from '@/features/teams/checkout-preview';
import { cn } from '@/lib/utils';

function Avatar({ agent }: { agent: Agent }) {
  return (
    <span
      aria-hidden="true"
      className="avatar-tint grid size-8 shrink-0 place-items-center rounded-full font-mono text-sm font-semibold"
      style={{ '--avatar-hue': agents[agent].hue } as CSSProperties}
    >
      {agent[0]}
    </span>
  );
}

function TeamMap({ selected, stage, inspect }: { selected: Agent; stage: Stage; inspect: (agent: Agent) => void }) {
  const reassigned = stage.phase === 'reassigned' || verified(stage);
  const node = (agent: Agent) => {
    const role = agent === 'Sol' && reassigned ? 'Tester' : agents[agent].role;
    const status = presence(agent, stage);
    return (
      <button
        type="button"
        aria-label={`${agent} ${role} ${status}`}
        aria-pressed={agent === selected}
        onClick={() => inspect(agent)}
        className={cn(
          'bg-card border-border hover:border-primary-ink focus-visible:ring-ring relative flex w-full cursor-pointer items-center gap-2 rounded-lg border p-2 text-left sm:gap-3 sm:p-3 shadow-sm transition-colors outline-none focus-visible:ring-2',
          agent === 'Kit' && 'min-[380px]:col-span-2 min-[860px]:col-span-1',
          agent === selected && 'border-primary-ink ring-primary/40 ring-4',
        )}
      >
        <Avatar agent={agent} />
        <span className="flex flex-col gap-0.5">
          <span className="text-sm font-semibold">{agent}</span>
          <span className="text-muted-foreground text-xs">{role}</span>
          <span
            className={cn(
              'mt-1 flex items-center gap-1.5 font-mono text-[11px]',
              status === 'Offline'
                ? 'text-danger-ink'
                : status === 'Testing'
                  ? 'text-primary-ink'
                  : status === 'Waiting'
                    ? 'text-warning-ink'
                    : 'text-muted-foreground',
            )}
          >
            <span className={cn('size-1.5 rounded-full', status === 'Ready' ? 'bg-success' : 'bg-current')} />
            {status}
          </span>
        </span>
      </button>
    );
  };
  return (
    <section aria-label="Team map" className="border-border overflow-hidden rounded-xl border">
      <div className="bg-card border-border flex flex-wrap items-center justify-between gap-2 border-b px-4 py-3">
        <h2 className="flex items-center gap-2 text-sm font-semibold">
          <WorkflowIcon className="text-primary-ink size-4" />
          Checkout team
        </h2>
        <span className="text-muted-foreground font-mono text-xs">r17 · {stage.cost} of $3.00</span>
      </div>
      <div className="relative grid grid-cols-1 items-center gap-2 bg-[radial-gradient(var(--dot)_1px,transparent_1px)] bg-size-[12px_12px] p-3 min-[380px]:grid-cols-2 min-[640px]:gap-y-3 min-[640px]:p-4 min-[860px]:grid-cols-4 min-[860px]:gap-x-[8%] min-[860px]:px-6 min-[860px]:py-5">
        <div aria-hidden="true" className="absolute inset-x-6 inset-y-5 hidden min-[860px]:block">
          <svg
            viewBox="0 0 1000 200"
            preserveAspectRatio="none"
            className="text-muted-foreground/70 h-full w-full"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.6"
          >
            <path d="M180 100H270 M450 100H490Q500 100 500 90V55Q500 46 510 46H550 M490 100Q500 100 500 110V145Q500 154 510 154H550" />
            <path d="M244 95L250 100 244 105 M517 41L523 46 517 51 M517 149L523 154 517 159" />
            {reassigned ? (
              <path
                className="text-primary-ink"
                d="M820 100H780Q770 100 770 110V144Q770 154 760 154H720 M756 149L750 154 756 159"
              />
            ) : (
              <path
                opacity={stage.phase === 'expired' ? 0.3 : 1}
                strokeDasharray={stage.phase === 'expired' ? '5 5' : undefined}
                d="M720 46H760Q770 46 770 56V90Q770 100 780 100H820 M720 154H760Q770 154 770 144V110Q770 100 780 100 M785 95L791 100 785 105"
              />
            )}
          </svg>
        </div>
        {node('Quinn')}
        {node('Remy')}
        <div className="contents min-[860px]:flex min-[860px]:flex-col min-[860px]:gap-4">
          {node('Ada')}
          {node('Sol')}
        </div>
        {node('Kit')}
      </div>
      <div className="border-border bg-card flex flex-wrap items-center justify-between gap-3 border-t px-4 py-3">
        <div className="flex flex-col gap-1" aria-live="polite">
          <h3 className="text-sm font-semibold">{stage.title}</h3>
          <p className="text-muted-foreground text-[13px]">{stage.detail}</p>
        </div>
      </div>
    </section>
  );
}

function Conversation({ selected, stage }: { selected: Agent; stage: Stage }) {
  const [channel, setChannel] = useState<'team' | 'direct'>('team');
  const posts = conversation(selected, stage, channel);
  return (
    <section className="border-border bg-card min-w-0 rounded-xl border p-3 sm:p-4">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <h2 className="text-sm font-semibold">{selected}’s view</h2>
        <Segmented
          label="Conversation"
          size="sm"
          className="max-sm:[&_button]:px-1.5"
          value={channel}
          options={[
            { value: 'team', label: '#checkout' },
            { value: 'direct', label: 'Private', icon: <LockKeyholeIcon /> },
          ]}
          onChange={setChannel}
        />
      </div>
      <p className="text-muted-foreground mt-2 text-[13px]">{activity(selected, stage)}</p>
      <ul aria-label="Messages" className="divide-border mt-3 divide-y">
        {posts.map((m) => (
          <li key={m.time} className="flex gap-3 py-3 last:pb-0">
            <Avatar agent={m.author} />
            <div className="flex flex-col gap-1 text-[13px]">
              <div className="flex flex-wrap items-baseline gap-2">
                <strong className="font-semibold">
                  {m.author}
                  {m.recipient && ' → ' + m.recipient}
                </strong>
                <span className="text-muted-foreground font-mono text-[11px]">{m.time}</span>
              </div>
              <p>{m.body}</p>
            </div>
          </li>
        ))}
      </ul>
      {!posts.length && (
        <p className="text-muted-foreground border-border rounded-lg border border-dashed p-5 text-center text-sm">
          No private messages for {selected}.
        </p>
      )}
    </section>
  );
}

export function TeamsScreen() {
  const [step, setStep] = useState(0);
  const stage = stages[step];
  const [selected, inspect] = useState<Agent>(stages[0].focus);
  function advance(next: number) {
    setStep(next);
    inspect(stages[next].focus);
  }
  return (
    <div className="flex flex-col gap-5">
      <PageHeader
        eyebrow="Agent teams"
        title="Prevent duplicate charges on retry"
        badge={<Badge variant="outline">Design preview</Badge>}
        description="Sample run. Select an agent to inspect its messages. Actions only change this simulation."
        actions={
          <Button variant="outline" onClick={() => advance(0)}>
            <RotateCcwIcon />
            Reset
          </Button>
        }
      />
      <TeamMap selected={selected} stage={stage} inspect={inspect} />
      <div className="grid grid-cols-1 items-start gap-5 md:grid-cols-[minmax(0,1.5fr)_minmax(16rem,1fr)]">
        <Conversation key={step} selected={selected} stage={stage} />
        <section className="bg-card border-border flex min-w-0 flex-col gap-4 rounded-xl border p-3 sm:p-4">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <h2 className="text-sm font-semibold">Verification history</h2>
            <span className="micro text-muted-foreground">Anycast</span>
          </div>
          <ol className="flex flex-col text-[13px]">
            {stages.slice(0, step + 1).map((item, i) => (
              <li className="group relative flex items-center gap-3 pb-4 last:pb-0" key={item.time}>
                <span aria-hidden="true" className="bg-border absolute top-4 bottom-0 left-2 w-px group-last:hidden" />
                <span
                  aria-hidden="true"
                  className={cn(
                    'relative grid size-4 shrink-0 place-items-center rounded-full',
                    i === step ? 'bg-primary text-primary-foreground' : 'bg-muted text-muted-foreground',
                  )}
                >
                  <CheckIcon className="size-3" />
                </span>
                <span>{item.event}</span>
                <span className="text-muted-foreground ml-auto font-mono text-[11px]">{item.time}</span>
              </li>
            ))}
          </ol>
          <Button className="w-full" onClick={() => advance((step + 1) % stages.length)}>
            {stage.action}
            <ArrowRightIcon />
          </Button>
        </section>
      </div>
    </div>
  );
}
