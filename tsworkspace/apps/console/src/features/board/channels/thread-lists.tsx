import { useForm } from '@tanstack/react-form';
import type { board } from '@trogonai/proto';

import { FaultAlert } from '@/components/fault-alert';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Textarea } from '@/components/ui/textarea';

import { firstLine, labelLines, taskStateOptions, type TaskStateFilter } from './model';
import { useActivityQuery, useTasksQuery, useThreadsQuery, type TaskFilters, type ThreadFilters } from './queries';

const selectClass =
  'border-input bg-card h-8 rounded-lg border px-2 text-[13px] outline-none focus-visible:ring-3 focus-visible:ring-ring/50';

function Row({
  title,
  context,
  current,
  onOpen,
  children,
}: {
  title: string;
  context?: string;
  current: boolean;
  onOpen: () => void;
  children?: React.ReactNode;
}) {
  return (
    <li className="flex flex-col gap-0.5">
      <button
        type="button"
        aria-current={current ? 'true' : undefined}
        onClick={onOpen}
        className="hover:bg-muted aria-[current=true]:bg-sidebar-accent rounded-md px-2 py-1.5 text-left text-[13px]"
      >
        {title}
      </button>
      {context ? <small className="text-muted-foreground px-2 text-xs">{context}</small> : null}
      {children}
    </li>
  );
}

export interface SearchValues {
  text: string;
  labels: string;
  channelOnly: boolean;
}

export function SearchForm({
  label,
  values,
  active,
  onSearch,
  onClear,
}: {
  label: string;
  values: SearchValues;
  active: boolean;
  onSearch: (values: SearchValues) => void;
  onClear: () => void;
}) {
  const form = useForm({
    defaultValues: values,
    onSubmit: ({ value }) => onSearch(value),
  });
  return (
    <form
      role="search"
      className="flex flex-col gap-2"
      onSubmit={(event) => {
        event.preventDefault();
        void form.handleSubmit();
      }}
    >
      <form.Field name="text">
        {(field) => (
          <div className="flex flex-col gap-1">
            <Label htmlFor="search-text">{label}</Label>
            <Input
              id="search-text"
              type="search"
              autoComplete="off"
              value={field.state.value}
              onChange={(event) => field.handleChange(event.target.value)}
            />
          </div>
        )}
      </form.Field>
      <form.Field name="labels">
        {(field) => (
          <div className="flex flex-col gap-1">
            <Label htmlFor="search-labels">Filter by labels</Label>
            <Textarea
              id="search-labels"
              rows={2}
              placeholder="state=open|ready"
              aria-describedby="search-labels-help"
              value={field.state.value}
              onChange={(event) => field.handleChange(event.target.value)}
            />
            <small id="search-labels-help" className="text-muted-foreground text-xs">
              One filter per line. Enter a key to match any value.
            </small>
          </div>
        )}
      </form.Field>
      <form.Field name="channelOnly">
        {(field) => (
          <label className="flex items-center gap-2 text-[13px]">
            <input
              type="checkbox"
              checked={field.state.value}
              onChange={(event) => field.handleChange(event.target.checked)}
            />
            Current channel only
          </label>
        )}
      </form.Field>
      <div className="flex gap-2">
        <Button type="submit" size="sm">
          Search
        </Button>
        {active ? (
          <Button type="button" size="sm" variant="outline" onClick={onClear}>
            Clear search
          </Button>
        ) : null}
      </div>
    </form>
  );
}

export function ThreadList({
  boardId,
  filters,
  hasSearch,
  currentThread,
  onOpen,
}: {
  boardId: string;
  filters: ThreadFilters;
  hasSearch: boolean;
  currentThread: string | undefined;
  onOpen: (threadId: string, messageId?: string) => void;
}) {
  const enabled = hasSearch || Boolean(filters.channel);
  const query = useThreadsQuery(boardId, filters, enabled);
  const threads = query.data?.threads ?? [];
  return (
    <div className="flex flex-col gap-2">
      <h2 className="text-sm font-semibold">{hasSearch ? 'Search results' : 'Threads'}</h2>
      {query.error ? <FaultAlert error={query.error} title="Could not load threads" /> : null}
      {!enabled ? (
        <p className="text-muted-foreground text-[13px]">Select a channel to browse its threads.</p>
      ) : !query.isPending && !query.error && threads.length === 0 ? (
        <p className="text-muted-foreground text-[13px]">{hasSearch ? 'No matching threads.' : 'No threads yet.'}</p>
      ) : null}
      <ul className="flex flex-col gap-1">
        {threads.map((thread) => (
          <Row
            key={thread.threadId}
            title={firstLine(thread.root)}
            context={[thread.channel, thread.root?.author, `${thread.messageCount} messages`]
              .filter(Boolean)
              .join(' · ')}
            current={thread.threadId === currentThread}
            onOpen={() => onOpen(thread.threadId)}
          />
        ))}
      </ul>
    </div>
  );
}

export function ActivityList({
  boardId,
  filters,
  hasSearch,
  currentThread,
  onOpen,
}: {
  boardId: string;
  filters: ThreadFilters;
  hasSearch: boolean;
  currentThread: string | undefined;
  onOpen: (threadId: string, messageId?: string) => void;
}) {
  const query = useActivityQuery(boardId, filters, true);
  const seen = new Set<string>();
  const entries: board.Event[] = [];
  for (const event of [...(query.data?.events ?? [])].reverse()) {
    const message = event.message;
    if (!message || !event.threadId || seen.has(message.id) || !message.content) continue;
    seen.add(message.id);
    entries.push(event);
  }
  return (
    <div className="flex flex-col gap-2">
      <h2 className="text-sm font-semibold">Recent activity</h2>
      {query.error ? <FaultAlert error={query.error} title="Could not load activity" /> : null}
      {!query.isPending && !query.error && entries.length === 0 ? (
        <p className="text-muted-foreground text-[13px]">
          {hasSearch ? 'No matching activity.' : 'No recent activity.'}
        </p>
      ) : null}
      <ul className="flex flex-col gap-1">
        {entries.map((event) => (
          <Row
            key={event.message!.id}
            title={firstLine(event.message)}
            context={[event.channel, event.message!.author].filter(Boolean).join(' · ')}
            current={event.threadId === currentThread}
            onOpen={() => onOpen(event.threadId!, event.message!.id)}
          />
        ))}
      </ul>
    </div>
  );
}

interface TaskFormValues {
  state: TaskStateFilter;
  channel: string;
  owner: string;
  assignee: string;
  labels: string;
}

export function TaskFilterForm({
  filters,
  onFilter,
}: {
  filters: TaskFilters;
  onFilter: (filters: TaskFilters) => void;
}) {
  const form = useForm({
    defaultValues: {
      state: filters.state,
      channel: filters.channel,
      owner: filters.owner,
      assignee: filters.assignee,
      labels: filters.labels.join('\n'),
    } as TaskFormValues,
    onSubmit: ({ value }) =>
      onFilter({
        state: value.state,
        channel: value.channel.trim(),
        owner: value.owner.trim(),
        assignee: value.assignee.trim(),
        labels: labelLines(value.labels),
      }),
  });
  const text = (name: 'channel' | 'owner' | 'assignee', label: string, placeholder: string) => (
    <form.Field name={name}>
      {(field) => (
        <div className="flex flex-col gap-1">
          <Label htmlFor={`task-filter-${name}`}>{label}</Label>
          <Input
            id={`task-filter-${name}`}
            placeholder={placeholder}
            autoComplete="off"
            value={field.state.value}
            onChange={(event) => field.handleChange(event.target.value)}
          />
        </div>
      )}
    </form.Field>
  );
  return (
    <form
      aria-label="Task filters"
      className="flex flex-col gap-2"
      onSubmit={(event) => {
        event.preventDefault();
        void form.handleSubmit();
      }}
    >
      <form.Field name="state">
        {(field) => (
          <div className="flex flex-col gap-1">
            <Label htmlFor="task-filter-state">Task state</Label>
            <select
              id="task-filter-state"
              className={selectClass}
              value={field.state.value}
              onChange={(event) => field.handleChange(event.target.value as TaskStateFilter)}
            >
              {taskStateOptions.map((option) => (
                <option key={option.value} value={option.value}>
                  {option.label}
                </option>
              ))}
            </select>
          </div>
        )}
      </form.Field>
      {text('channel', 'Task channel', 'Channel or prefix/')}
      {text('owner', 'Task owner', 'Actor ID or me')}
      {text('assignee', 'Task assignee', 'Actor ID or me')}
      <form.Field name="labels">
        {(field) => (
          <div className="flex flex-col gap-1">
            <Label htmlFor="task-filter-labels">Task labels</Label>
            <Textarea
              id="task-filter-labels"
              rows={2}
              placeholder="priority=high"
              value={field.state.value}
              onChange={(event) => field.handleChange(event.target.value)}
            />
          </div>
        )}
      </form.Field>
      <Button type="submit" size="sm">
        Filter tasks
      </Button>
    </form>
  );
}

export function TaskList({
  boardId,
  filters,
  currentThread,
  onOpen,
}: {
  boardId: string;
  filters: TaskFilters;
  currentThread: string | undefined;
  onOpen: (threadId: string) => void;
}) {
  const query = useTasksQuery(boardId, filters, true);
  const tasks = query.data?.pages.flatMap((page) => page.tasks) ?? [];
  return (
    <div className="flex flex-col gap-2">
      <h2 className="text-sm font-semibold">Tasks</h2>
      {query.error ? <FaultAlert error={query.error} title="Could not load tasks" /> : null}
      {!query.isPending && !query.error && tasks.length === 0 ? (
        <p className="text-muted-foreground text-[13px]">No tasks match.</p>
      ) : null}
      <ul className="flex flex-col gap-1">
        {tasks.map((entry) => (
          <Row
            key={entry.threadId}
            title={firstLine(entry.root)}
            context={[
              entry.channel,
              entry.task?.state,
              entry.task?.assignee ? `assigned to ${entry.task.assignee}` : '',
              entry.owner ? `owner ${entry.owner}` : '',
            ]
              .filter(Boolean)
              .join(' · ')}
            current={entry.threadId === currentThread}
            onOpen={() => onOpen(entry.threadId)}
          >
            {entry.task?.state ? <Badge variant="outline">{entry.task.state}</Badge> : null}
          </Row>
        ))}
      </ul>
      {query.hasNextPage ? (
        <Button
          size="sm"
          variant="outline"
          disabled={query.isFetchingNextPage}
          onClick={() => void query.fetchNextPage()}
        >
          Load more tasks
        </Button>
      ) : null}
    </div>
  );
}
