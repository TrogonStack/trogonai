import { create } from '@bufbuild/protobuf';
import { board } from '@trogonai/proto';
import { useEffect, useLayoutEffect, useRef, useState, type FormEvent } from 'react';

import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Textarea } from '@/components/ui/textarea';

import { Markdown } from '../markdown/markdown';
import { MessageAttachments } from './attachments';
import { MessageDelivery, type ExternalMessage } from './external';
import { reactionGlyph, reactionIds, reactionName } from './model';
import { failure, useNotify } from './notice';
import { useChangeReaction, useWriteMessage } from './queries';
import { dropWriteKey, writeKey } from './tab-state';

type Editing = 'none' | 'content' | 'delete' | 'label';

type WriteAction = Parameters<ReturnType<typeof useWriteMessage>['mutateAsync']>[0]['action'];

// What the viewer saw when an editor opened. Live refreshes leave it alone, so a write still names
// the revision and labels it was based on and Board refuses it if they have since changed.
interface Snapshot {
  revision: bigint;
  content: board.Message['content'];
  labels: Record<string, string>;
}

const snapshotOf = (message: board.Message): Snapshot => ({
  revision: message.revision,
  content: message.content,
  labels: { ...message.labels },
});

export function MessageItem({
  boardId,
  threadId,
  message,
  highlighted,
  delivery,
}: {
  boardId: string;
  threadId: string;
  message: board.Message;
  highlighted: boolean;
  // Set once the thread links to a Slack thread: this message's record, which may be absent.
  delivery?: { record: ExternalMessage | undefined };
}) {
  const [editing, setEditing] = useState<Editing>('none');
  const [draft, setDraft] = useState(message.content?.markdown ?? '');
  const [labelKey, setLabelKey] = useState('');
  const [labelValue, setLabelValue] = useState('');
  const [base, setBase] = useState(() => snapshotOf(message));
  // One write key per editor, reused until Board acknowledges the same write.
  const [owners] = useState(() => ({ content: {}, delete: {}, label: {} }));
  const write = useWriteMessage(boardId);
  const react = useChangeReaction(boardId);
  const notify = useNotify();
  const deleted = !message.content;
  const labels = Object.entries(message.labels);
  const element = useRef<HTMLElement>(null);
  useEffect(() => {
    if (highlighted) element.current?.focus();
  }, [highlighted]);

  // An update can remove the count the viewer has focused. The picker takes the focus then, so the
  // keyboard stays on this message.
  const picker = useRef<HTMLElement>(null);
  const focusedCount = useRef<HTMLElement>(null);
  useLayoutEffect(() => {
    if (!focusedCount.current || focusedCount.current.isConnected) return;
    focusedCount.current = null;
    if (document.activeElement === document.body) picker.current?.focus();
  }, [message.reactions]);

  const openEditor = (next: Editing) => {
    setBase(snapshotOf(message));
    setEditing(next);
  };

  const send = async (owner: object, action: WriteAction) => {
    const request = { boardId, threadId, action };
    const receipt = await write.mutateAsync({ ...request, idempotencyKey: writeKey(owner, request) });
    dropWriteKey(owner);
    return receipt;
  };

  const run = async (action: () => Promise<unknown>, saved: string) => {
    try {
      await action();
      setEditing('none');
      notify(saved);
    } catch (error) {
      notify(failure(error), true);
    }
  };

  const saveEdit = (event: FormEvent) => {
    event.preventDefault();
    if (draft === (base.content?.markdown ?? '')) return setEditing('none');
    void run(
      () =>
        send(owners.content, {
          case: 'edit',
          value: {
            messageId: message.id,
            ifRevision: base.revision,
            content: { markdown: draft, blocks: base.content?.blocks ?? [] },
          },
        }),
      'Message edited.',
    );
  };

  const changeLabel = (remove: boolean) => {
    const key = labelKey.trim();
    if (!key) return notify('Enter a label key.', true);
    const current = base.labels[key];
    const change = create(board.LabelChangeSchema, {
      key,
      condition: current === undefined ? { case: 'absent', value: {} } : { case: 'equals', value: current },
      ...(remove ? {} : { value: labelValue }),
    });
    void run(
      () => send(owners.label, { case: 'labels', value: { messageId: message.id, changes: [change] } }),
      remove ? 'Label removed.' : 'Label saved.',
    );
  };

  const toggleReaction = (emoji: string, viewerReacted: boolean) =>
    react.mutate(
      { boardId, threadId, messageId: message.id, emoji, remove: viewerReacted, idempotencyKey: crypto.randomUUID() },
      { onError: (error) => notify(failure(error), true) },
    );

  return (
    <article
      ref={element}
      tabIndex={highlighted ? -1 : undefined}
      aria-label={`Message from ${message.author}`}
      data-message={message.id}
      data-highlight={highlighted}
      className="border-border flex flex-col gap-2 rounded-lg border p-3 data-[highlight=true]:ring-2"
    >
      <header className="text-muted-foreground flex flex-wrap items-center gap-2 text-xs">
        <strong className="text-foreground">{message.author}</strong>
        <span>revision {String(message.revision)}</span>
        {message.mentions.length > 0 ? <span>mentions {message.mentions.join(', ')}</span> : null}
      </header>
      {deleted ? (
        <p className="text-muted-foreground text-[13px] italic">This message was deleted.</p>
      ) : editing === 'content' ? (
        <form onSubmit={saveEdit} aria-label="Message editor" className="flex flex-col gap-2">
          <Label htmlFor={`edit-${message.id}`}>Edit message</Label>
          <Textarea
            id={`edit-${message.id}`}
            rows={3}
            value={draft}
            onChange={(event) => setDraft(event.target.value)}
          />
          <div className="flex gap-2">
            <Button type="submit" size="sm" disabled={write.isPending}>
              Save edit
            </Button>
            <Button type="button" size="sm" variant="outline" onClick={() => setEditing('none')}>
              Cancel edit
            </Button>
          </div>
        </form>
      ) : (
        <>
          <Markdown source={message.content!.markdown} />
          {message.content!.attachments.length > 0 ? (
            <MessageAttachments boardId={boardId} attachments={message.content!.attachments} />
          ) : null}
        </>
      )}
      {labels.length > 0 ? (
        <ul aria-label="Labels" className="flex flex-wrap gap-1">
          {labels.map(([key, value]) => (
            <li key={key}>
              {message.canLabel && !key.startsWith('board.') ? (
                <button
                  type="button"
                  aria-label={`Edit label ${key}`}
                  onClick={() => {
                    setLabelKey(key);
                    setLabelValue(value);
                    openEditor('label');
                  }}
                >
                  <Badge variant="outline">{`${key}=${value}`}</Badge>
                </button>
              ) : (
                <Badge variant="outline">{`${key}=${value}`}</Badge>
              )}
            </li>
          ))}
        </ul>
      ) : null}
      {!deleted ? (
        <div className="flex flex-wrap items-center gap-1" aria-label="Reactions" role="group">
          {message.reactions.map((reaction) => (
            <Button
              key={reaction.emoji}
              size="xs"
              variant={reaction.viewerReacted ? 'default' : 'outline'}
              aria-pressed={reaction.viewerReacted}
              aria-label={`${reactionName(reaction.emoji)}, ${reaction.count} ${reaction.count === 1 ? 'reaction' : 'reactions'}`}
              onFocus={(event) => (focusedCount.current = event.currentTarget)}
              onBlur={() => (focusedCount.current = null)}
              onClick={() => toggleReaction(reaction.emoji, reaction.viewerReacted)}
            >
              {reactionGlyph(reaction.emoji)} {reaction.count}
            </Button>
          ))}
          <details className="relative">
            <summary ref={picker} className="cursor-pointer text-xs">
              Add reaction
            </summary>
            <div className="bg-popover border-border absolute z-10 flex flex-wrap gap-1 rounded-md border p-1">
              {reactionIds.map((id) => {
                const selected = message.reactions.some((reaction) => reaction.emoji === id && reaction.viewerReacted);
                return (
                  <Button
                    key={id}
                    size="icon-xs"
                    variant="ghost"
                    aria-label={reactionName(id)}
                    aria-pressed={selected}
                    title={reactionName(id)}
                    onClick={() => toggleReaction(id, selected)}
                  >
                    {reactionGlyph(id)}
                  </Button>
                );
              })}
            </div>
          </details>
        </div>
      ) : null}
      {delivery && !deleted ? <MessageDelivery record={delivery.record} /> : null}
      {editing === 'label' ? (
        <form
          aria-label="Label editor"
          className="flex flex-col gap-2"
          onSubmit={(event) => {
            event.preventDefault();
            changeLabel(false);
          }}
        >
          <Label htmlFor={`label-key-${message.id}`}>Label key</Label>
          <Input
            id={`label-key-${message.id}`}
            value={labelKey}
            onChange={(event) => setLabelKey(event.target.value)}
          />
          <Label htmlFor={`label-value-${message.id}`}>Label value</Label>
          <Input
            id={`label-value-${message.id}`}
            value={labelValue}
            onChange={(event) => setLabelValue(event.target.value)}
          />
          <div className="flex gap-2">
            <Button type="submit" size="sm">
              Save label
            </Button>
            {labelKey.trim() in base.labels ? (
              <Button type="button" size="sm" variant="outline" onClick={() => changeLabel(true)}>
                Remove label
              </Button>
            ) : null}
            <Button type="button" size="sm" variant="outline" onClick={() => setEditing('none')}>
              Cancel
            </Button>
          </div>
        </form>
      ) : null}
      {editing === 'delete' ? (
        <div role="group" aria-label="Confirm delete" className="flex items-center gap-2 text-[13px]">
          <span>Delete this message?</span>
          <Button
            size="sm"
            variant="danger"
            onClick={() =>
              void run(
                () =>
                  send(owners.delete, {
                    case: 'delete',
                    value: { messageId: message.id, ifRevision: base.revision },
                  }),
                'Message deleted.',
              )
            }
          >
            Confirm delete
          </Button>
          <Button size="sm" variant="outline" onClick={() => setEditing('none')}>
            Keep message
          </Button>
        </div>
      ) : null}
      {editing === 'none' && !deleted ? (
        <div className="flex flex-wrap gap-2">
          {message.canEdit ? (
            <>
              <Button
                size="xs"
                variant="ghost"
                onClick={() => {
                  setDraft(message.content?.markdown ?? '');
                  openEditor('content');
                }}
              >
                Edit message
              </Button>
              <Button size="xs" variant="ghost" onClick={() => openEditor('delete')}>
                Delete message
              </Button>
            </>
          ) : null}
          {message.canLabel ? (
            <Button
              size="xs"
              variant="ghost"
              onClick={() => {
                setLabelKey('');
                setLabelValue('');
                openEditor('label');
              }}
            >
              Edit labels
            </Button>
          ) : null}
        </div>
      ) : null}
    </article>
  );
}
