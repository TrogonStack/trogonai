import type { board } from '@trogonai/proto';
import { useEffect, useRef, useState } from 'react';

import { FaultAlert } from '@/components/fault-alert';
import { PageHeader } from '@/components/page-header';
import { Button } from '@/components/ui/button';

import { PostComposer } from './composer';
import { isNewer, readPositions, savePositions, unreadKey, type TaskStateFilter } from './model';
import { NoticeProvider } from './notice';
import { useBoardTail, useChannelsBoardQuery, type TaskFilters, type ThreadFilters } from './queries';
import { SchedulesPanel } from './schedules-panel';
import type { ChannelsSearch } from './search';
import { ActivityList, SearchForm, TaskFilterForm, TaskList, ThreadList } from './thread-lists';
import { ThreadView } from './thread-view';

const seenMessages = new Set<string>();

function remember(id: string) {
  seenMessages.add(id);
  if (seenMessages.size > 256) seenMessages.delete(seenMessages.values().next().value!);
}

// Browser notifications are a convenience: a mention, or an agent waiting on a reviewer.
export function notifyEvents(
  events: board.Event[],
  boardId: string,
  viewer: string,
  open: (threadId: string, messageId?: string) => void,
) {
  const Notifications = window.Notification;
  if (!viewer || Notifications?.permission !== 'granted') return;
  for (const event of events) {
    const { kind, message, threadId, channel } = event;
    try {
      if (kind === 'task.permission_requested' && threadId) {
        const permission = event.task?.permission;
        const key = JSON.stringify(['permission', threadId, String(permission?.epoch), permission?.requestId]);
        if (!permission?.requestId || seenMessages.has(key)) continue;
        remember(key);
        const notification = new Notifications('Agent permission requested', {
          body: 'A supervised task is waiting for a reviewer decision.',
          tag: `board:${boardId}:permission:${threadId}`,
        });
        notification.onclick = () => {
          notification.close();
          window.focus();
          open(threadId);
        };
        continue;
      }
      if (
        kind !== 'message.posted' ||
        !threadId ||
        !channel ||
        !message?.id ||
        !message.content ||
        message.author === viewer ||
        !message.mentions.includes(viewer) ||
        seenMessages.has(message.id)
      ) {
        continue;
      }
      remember(message.id);
      const notification = new Notifications(`${message.author} in #${channel}`, {
        body: message.content.markdown.split('\n', 1)[0] ?? '',
        tag: `board:${boardId}:${message.id}`,
      });
      notification.onclick = () => {
        notification.close();
        window.focus();
        open(threadId, message.id);
      };
    } catch {
      // Notification support never affects live updates.
    }
  }
}

export function ChannelInspector({
  boardId,
  search,
  onSearch,
}: {
  boardId: string;
  search: ChannelsSearch;
  onSearch: (next: ChannelsSearch) => void;
}) {
  const boardQuery = useChannelsBoardQuery(boardId);
  const info = boardQuery.data;
  const viewer = info?.viewerActor ?? '';
  const channels = info?.channels ?? [];
  const view = search.view ?? 'threads';
  const labels = search.label ?? [];
  const hasSearch = Boolean(search.text) || labels.length > 0;
  const channel = search.channel ?? '';

  const open = (threadId: string, messageId?: string) => onSearch({ ...search, thread: threadId, message: messageId });
  const openRef = useRef(open);
  openRef.current = open;
  useBoardTail(boardId, {
    enabled: true,
    onEvents: (events) => notifyEvents(events, boardId, viewer, (id, message) => openRef.current(id, message)),
  });

  // A channel counts as read once the viewer has looked at it without a search or another view in the way.
  const storeKey = viewer ? unreadKey(boardId, viewer) : undefined;
  const [seen, setSeen] = useState<Record<string, string>>({});
  useEffect(() => {
    if (storeKey) setSeen(readPositions(storeKey));
  }, [storeKey]);
  const position = info?.channelActivity[channel];
  useEffect(() => {
    if (!storeKey || view !== 'threads' || hasSearch || !channel || position === undefined) return;
    const stored = readPositions(storeKey);
    if (!isNewer(position, stored[channel]) && !isNewer(position, seen[channel])) return;
    const next = { ...stored, [channel]: String(position) };
    savePositions(storeKey, next);
    setSeen(next);
  }, [storeKey, view, hasSearch, channel, position, seen]);

  const [notifications, setNotifications] = useState(() => window.Notification?.permission);
  const threadFilters: ThreadFilters = {
    channel: hasSearch ? (search.channelOnly ? channel : '') : channel,
    text: search.text ?? '',
    labels,
  };
  const taskFilters: TaskFilters = {
    state: search.taskState ?? 'open',
    channel: search.taskChannel ?? '',
    owner: search.taskOwner ?? '',
    assignee: search.taskAssignee ?? '',
    labels: search.taskLabel ?? [],
  };

  const clearView = (next: ChannelsSearch): ChannelsSearch => ({
    ...next,
    text: undefined,
    label: undefined,
    channelOnly: undefined,
  });

  return (
    <NoticeProvider>
      <div className="flex flex-col gap-4">
        <PageHeader eyebrow="Board" title={info?.name || 'Channels'} />
        {boardQuery.error ? <FaultAlert error={boardQuery.error} title="Could not load the board" /> : null}
        {viewer && notifications === 'default' ? (
          <div>
            <Button
              size="sm"
              variant="outline"
              onClick={() => void window.Notification.requestPermission().then(setNotifications)}
            >
              Enable mention notifications
            </Button>
          </div>
        ) : null}
        <div className="grid items-start gap-6 lg:grid-cols-[14rem_minmax(0,22rem)_minmax(0,1fr)]">
          <nav aria-label="Channels" className="flex flex-col gap-1">
            <Button
              variant="ghost"
              size="sm"
              aria-current={view === 'activity' ? 'true' : undefined}
              className="aria-[current=true]:bg-sidebar-accent justify-start"
              onClick={() => onSearch(clearView({ ...search, view: 'activity' }))}
            >
              Activity
            </Button>
            <Button
              variant="ghost"
              size="sm"
              aria-current={view === 'tasks' ? 'true' : undefined}
              className="aria-[current=true]:bg-sidebar-accent justify-start"
              onClick={() => onSearch(clearView({ ...search, view: 'tasks' }))}
            >
              Tasks
            </Button>
            <h2 className="micro text-muted-foreground mt-2">Channels</h2>
            {boardQuery.isSuccess && channels.length === 0 ? (
              <p className="text-muted-foreground text-[13px]">No channels yet.</p>
            ) : null}
            <ul className="flex flex-col gap-0.5">
              {channels.map((name) => {
                const unread = isNewer(info?.channelActivity[name], seen[name]);
                const current = view === 'threads' && name === channel;
                return (
                  <li key={name}>
                    <button
                      type="button"
                      aria-current={current ? 'true' : undefined}
                      aria-description={unread ? 'Unread activity' : undefined}
                      className="hover:bg-muted aria-[current=true]:bg-sidebar-accent flex w-full items-center justify-between rounded-md px-2 py-1.5 text-left text-[13px]"
                      onClick={() =>
                        onSearch(
                          clearView({
                            ...search,
                            channel: name,
                            view: undefined,
                            thread: undefined,
                            message: undefined,
                          }),
                        )
                      }
                    >
                      {name}
                      {unread ? (
                        <span aria-hidden="true" data-testid="unread" className="bg-primary size-2 rounded-full" />
                      ) : null}
                    </button>
                  </li>
                );
              })}
            </ul>
          </nav>

          <section aria-label="Threads" className="flex flex-col gap-4">
            {view === 'tasks' ? (
              <TaskFilterForm
                key={JSON.stringify(taskFilters)}
                filters={taskFilters}
                onFilter={(next) =>
                  onSearch({
                    ...search,
                    taskState: next.state === 'open' ? undefined : (next.state as TaskStateFilter),
                    taskChannel: next.channel || undefined,
                    taskOwner: next.owner || undefined,
                    taskAssignee: next.assignee || undefined,
                    taskLabel: next.labels.length > 0 ? next.labels : undefined,
                  })
                }
              />
            ) : (
              <SearchForm
                key={JSON.stringify([search.text, labels, search.channelOnly])}
                label={view === 'activity' ? 'Search activity' : 'Search threads'}
                values={{
                  text: search.text ?? '',
                  labels: labels.join('\n'),
                  channelOnly: Boolean(search.channelOnly),
                }}
                active={hasSearch}
                onSearch={(values) =>
                  onSearch({
                    ...search,
                    text: values.text.trim() || undefined,
                    label: values.labels
                      .split('\n')
                      .map((line) => line.trim())
                      .filter(Boolean)
                      .filter((line, i, all) => all.indexOf(line) === i),
                    channelOnly: values.channelOnly || undefined,
                  })
                }
                onClear={() => onSearch(clearView(search))}
              />
            )}
            {view === 'tasks' ? (
              <TaskList boardId={boardId} filters={taskFilters} currentThread={search.thread} onOpen={open} />
            ) : view === 'activity' ? (
              <ActivityList
                boardId={boardId}
                filters={threadFilters}
                hasSearch={hasSearch}
                currentThread={search.thread}
                onOpen={open}
              />
            ) : (
              <ThreadList
                boardId={boardId}
                filters={threadFilters}
                hasSearch={hasSearch}
                currentThread={search.thread}
                onOpen={open}
              />
            )}
            <PostComposer
              key={channel}
              boardId={boardId}
              defaultChannel={channel}
              onOpenThread={(threadId) => onSearch({ ...search, thread: threadId, message: undefined })}
            />
            <SchedulesPanel boardId={boardId} />
          </section>

          <ThreadView boardId={boardId} threadId={search.thread} messageId={search.message} viewer={viewer} />
        </div>
      </div>
    </NoticeProvider>
  );
}
