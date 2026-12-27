import { FaultAlert } from '@/components/fault-alert';

import { ReplyForm } from './composer';
import { ExternalDeliveryPanel } from './external';
import { MessageItem } from './message-item';
import { useExternalDeliveryQuery, useThreadQuery } from './queries';
import { TaskPanel } from './task-panel';

export function ThreadView({
  boardId,
  threadId,
  messageId,
  viewer,
}: {
  boardId: string;
  threadId: string | undefined;
  messageId: string | undefined;
  viewer: string;
}) {
  const query = useThreadQuery(boardId, threadId);
  const thread = query.data;
  const external = useExternalDeliveryQuery(boardId, threadId);
  const records = external.data;
  const delivery = records?.kind === 'ready' && records.threadUrl ? records.messages : undefined;
  return (
    <section aria-label="Thread" className="flex flex-col gap-3">
      <h2 className="text-sm font-semibold">Thread{thread ? ` in #${thread.channel}` : ''}</h2>
      {!threadId ? <p className="text-muted-foreground text-[13px]">Open a thread to read and reply.</p> : null}
      {query.error ? <FaultAlert error={query.error} title="Could not load the thread" /> : null}
      {thread ? (
        <>
          <ExternalDeliveryPanel
            delivery={external.data}
            refreshing={external.isFetching}
            onRefresh={() => void external.refetch()}
          />
          {thread.task ? <TaskPanel boardId={boardId} thread={thread} viewer={viewer} /> : null}
          <div className="flex flex-col gap-2">
            {thread.messages.map((message) => (
              <MessageItem
                key={message.id}
                boardId={boardId}
                threadId={thread.threadId}
                message={message}
                highlighted={message.id === messageId}
                delivery={delivery ? { record: delivery.get(message.id) } : undefined}
              />
            ))}
          </div>
          {/* Another thread starts a fresh reply. */}
          <ReplyForm key={thread.threadId} boardId={boardId} threadId={thread.threadId} />
        </>
      ) : null}
    </section>
  );
}
