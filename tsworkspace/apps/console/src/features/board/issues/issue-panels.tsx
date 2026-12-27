import { create } from '@bufbuild/protobuf';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { board } from '@trogonai/proto';
import { useRef, useState } from 'react';

import { FaultAlert } from '@/components/fault-alert';
import { NativeSelect, TextField } from '@/components/field';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';

import { useBoardClient } from '../context';
import {
  dateField,
  fieldValue,
  multiField,
  newId,
  numberField,
  singleField,
  splitList,
  textField,
  validDate,
} from './model';
import { issueKeys, useRelationshipsQuery, useSuggestionsQuery } from './queries';

type Open = (boardId: string, issueId: string) => void;

/** The Console permalink of an issue, so a hierarchy link can be copied or opened in a new tab. */
export function issueHref(boardId: string, issueId: string): string {
  return `/boards/${encodeURIComponent(boardId)}/issues/${encodeURIComponent(issueId)}`;
}

function IssueLink({ target, onOpenIssue }: { target: board.HierarchyIssue; onOpenIssue: Open }) {
  return (
    <a
      href={issueHref(target.boardId, target.issueId)}
      className="text-left hover:underline"
      onClick={(event) => {
        // Modified and non-primary clicks keep the browser's own new tab or window behavior.
        if (event.button !== 0 || event.ctrlKey || event.metaKey || event.shiftKey || event.altKey) return;
        event.preventDefault();
        onOpenIssue(target.boardId, target.issueId);
      }}
    >
      #{String(target.number)} {target.title}
    </a>
  );
}

function ChildRow({
  child,
  hideClosed,
  onOpenIssue,
}: {
  child: board.HierarchyIssue;
  hideClosed: boolean;
  onOpenIssue: Open;
}) {
  const client = useBoardClient();
  const [expanded, setExpanded] = useState(false);
  const nested = useQuery({
    queryKey: ['board', child.boardId, 'issues', 'relationships', child.issueId],
    enabled: expanded,
    queryFn: ({ signal }) =>
      client.getIssueRelationships({ boardId: child.boardId, issueId: child.issueId }, { signal }),
  });
  if (hideClosed && child.closed) return null;
  const grandchildren = nested.data ? childrenOf(nested.data) : [];
  return (
    <li className="flex flex-col gap-1">
      <div className="flex items-center gap-2 text-[13px]">
        <Button
          type="button"
          variant="ghost"
          size="xs"
          aria-expanded={expanded}
          aria-label={`${expanded ? 'Collapse' : 'Expand'} #${child.number}`}
          onClick={() => setExpanded((value) => !value)}
        >
          {expanded ? 'Collapse' : 'Expand'}
        </Button>
        <IssueLink target={child} onOpenIssue={onOpenIssue} />
        {child.closed ? <Badge variant="secondary">Closed</Badge> : null}
      </div>
      {expanded ? (
        <div className="pl-6">
          {nested.error ? <FaultAlert error={nested.error} /> : null}
          {nested.isPending ? <p className="text-muted-foreground text-xs">Loading sub-issues</p> : null}
          {nested.data && grandchildren.length === 0 ? (
            <p className="text-muted-foreground text-xs">No sub-issues.</p>
          ) : null}
          <ul className="flex flex-col gap-1">
            {grandchildren.map((item) => (
              <ChildRow
                key={`${item.boardId}:${item.issueId}`}
                child={item}
                hideClosed={hideClosed}
                onOpenIssue={onOpenIssue}
              />
            ))}
          </ul>
        </div>
      ) : null}
    </li>
  );
}

function childrenOf(relationships: board.IssueRelationships): board.HierarchyIssue[] {
  return relationships.childIssueIds
    .map((id) => relationships.hierarchyIssues[id])
    .filter((item): item is board.HierarchyIssue => Boolean(item));
}

export function HierarchySection({
  boardId,
  issue,
  onOpenIssue,
}: {
  boardId: string;
  issue: board.Issue;
  onOpenIssue: Open;
}) {
  const relationships = useRelationshipsQuery(boardId, issue.id);
  const [hideClosed, setHideClosed] = useState(false);
  if (relationships.error) return <FaultAlert error={relationships.error} />;
  const data = relationships.data;
  if (!data) return null;
  const parent = data.parentIssueId ? data.hierarchyIssues[data.parentIssueId] : undefined;
  const children = childrenOf(data);
  if (!parent && children.length === 0) return null;
  return (
    <section aria-label="Hierarchy" className="flex flex-col gap-2">
      <h2 className="text-sm font-semibold">Hierarchy</h2>
      {parent ? (
        <p className="text-[13px]">
          Parent: <IssueLink target={parent} onOpenIssue={onOpenIssue} />
        </p>
      ) : null}
      {children.length > 0 ? (
        <>
          <p className="text-muted-foreground text-xs">
            {data.progress?.completed ?? 0} of {data.progress?.total ?? children.length} complete
          </p>
          <label className="flex items-center gap-2 text-[13px]">
            <input type="checkbox" checked={hideClosed} onChange={(event) => setHideClosed(event.target.checked)} />
            Hide closed sub-issues
          </label>
          <ul className="flex flex-col gap-1">
            {children.map((child) => (
              <ChildRow
                key={`${child.boardId}:${child.issueId}`}
                child={child}
                hideClosed={hideClosed}
                onOpenIssue={onOpenIssue}
              />
            ))}
          </ul>
        </>
      ) : null}
    </section>
  );
}

const ACTIONS = [
  ['addLabel', 'Add label'],
  ['setType', 'Set issue type'],
  ['addField', 'Set field'],
  ['addAssignee', 'Add assignee'],
  ['closeIssue', 'Close issue'],
  ['closeAsDuplicateOfIssueId', 'Mark as duplicate'],
] as const;
type ActionKind = (typeof ACTIONS)[number][0];

const VALUE_LABEL: Record<Exclude<ActionKind, 'addField' | 'closeIssue'>, string> = {
  addLabel: 'Label name',
  setType: 'Issue type',
  addAssignee: 'Principal ID',
  closeAsDuplicateOfIssueId: 'Canonical issue',
};

const FIELD_TYPES = [
  ['text', 'Text'],
  ['number', 'Number'],
  ['date', 'Date'],
  ['singleSelect', 'Single choice'],
  ['multiSelect', 'Multiple choices (comma separated)'],
] as const;
type FieldType = (typeof FIELD_TYPES)[number][0];

const CONFIDENCE = [
  ['', 'Unspecified'],
  ['LOW', 'Low'],
  ['MEDIUM', 'Medium'],
  ['HIGH', 'High'],
] as const;

function shownField(field: board.IssueField | undefined): string {
  const value = fieldValue(field);
  return Array.isArray(value) ? value.join(', ') : String(value ?? '');
}

/** One line naming the change, such as "Add label · bug" or "Set field · Size = 3". */
function describeSuggestion(action: board.SuggestionAction | undefined): string {
  const change = action?.change;
  if (!change?.case) return 'Unknown change';
  const name = ACTIONS.find(([id]) => id === change.case)?.[1] ?? change.case;
  const shown = change.case === 'addField' ? `${change.value.name} = ${shownField(change.value.value)}` : change.value;
  return `${name} · ${shown.replaceAll('_', ' ')}`;
}

function fieldOf(type: FieldType, value: string): board.IssueField {
  switch (type) {
    case 'number':
      return numberField(Number(value));
    case 'date':
      return dateField(value);
    case 'singleSelect':
      return singleField(value);
    case 'multiSelect':
      return multiField(splitList(value));
    default:
      return textField(value);
  }
}

function actionOf(kind: ActionKind, value: string, fieldName: string, fieldType: FieldType): board.SuggestionAction {
  if (kind === 'addField') {
    return create(board.SuggestionActionSchema, {
      change: {
        case: 'addField',
        value: create(board.SuggestedFieldSchema, { name: fieldName, value: fieldOf(fieldType, value) }),
      },
    });
  }
  return create(board.SuggestionActionSchema, { change: { case: kind, value } });
}

export function SuggestionsSection({ boardId, issue }: { boardId: string; issue: board.Issue }) {
  const client = useBoardClient();
  const queryClient = useQueryClient();
  const suggestions = useSuggestionsQuery(boardId, issue.id);
  const [kind, setKind] = useState<ActionKind>('addLabel');
  const [value, setValue] = useState('');
  const [reason, setReason] = useState('completed');
  const [fieldName, setFieldName] = useState('');
  const [fieldType, setFieldType] = useState<FieldType>('text');
  const [rationale, setRationale] = useState('');
  const [confidence, setConfidence] = useState('');
  // A retry of the same proposal keeps its key; a new proposal, even with the same content, gets a new one.
  const attempt = useRef<{ fingerprint: string; key: string }>(undefined);
  const refresh = (changesIssue: boolean) => {
    void queryClient.invalidateQueries({ queryKey: issueKeys.suggestions(boardId, issue.id) });
    if (changesIssue) void queryClient.invalidateQueries({ queryKey: issueKeys.all(boardId) });
  };
  const argument = kind === 'closeIssue' ? reason : value.trim();
  // A typed field value must read as its type, so a date is a real YYYY-MM-DD day and a number is finite.
  const typed =
    kind !== 'addField' ||
    (fieldType === 'date' ? validDate(argument) : fieldType !== 'number' || Number.isFinite(Number(argument)));
  const ready = kind === 'closeIssue' || (argument !== '' && typed && (kind !== 'addField' || fieldName.trim() !== ''));
  const propose = useMutation({
    mutationFn: () => {
      const request = {
        boardId,
        issueId: issue.id,
        action: actionOf(kind, argument, fieldName.trim(), fieldType),
        ...(rationale.trim() ? { rationale: rationale.trim() } : {}),
        ...(confidence ? { confidence } : {}),
      };
      const fingerprint = JSON.stringify([kind, argument, fieldName.trim(), fieldType, request.rationale, confidence]);
      if (attempt.current?.fingerprint !== fingerprint) attempt.current = { fingerprint, key: newId('suggest-web') };
      return client.proposeIssueSuggestion({ ...request, idempotencyKey: attempt.current.key });
    },
    onSuccess: () => {
      attempt.current = undefined;
      setValue('');
      setFieldName('');
      setRationale('');
      setConfidence('');
      refresh(false);
    },
  });
  const review = useMutation({
    mutationFn: ({ suggestion, approve }: { suggestion: board.IssueSuggestion; approve: boolean }) => {
      const request = {
        boardId,
        issueId: issue.id,
        id: suggestion.id,
        idempotencyKey: `review-web-${suggestion.id}-${approve ? 'approve' : 'dismiss'}`,
      };
      return approve ? client.approveIssueSuggestion(request) : client.dismissIssueSuggestion(request);
    },
    onSuccess: (_, { approve }) => refresh(approve),
  });
  const list = suggestions.data ?? [];
  return (
    <section aria-label="Suggestions" className="flex flex-col gap-2">
      <h2 className="text-sm font-semibold">Suggestions</h2>
      {suggestions.error ? <FaultAlert error={suggestions.error} /> : null}
      {suggestions.isSuccess && list.length === 0 ? (
        <p className="text-muted-foreground text-[13px]">No suggestions yet.</p>
      ) : null}
      <ul className="flex flex-col gap-2">
        {list.map((suggestion) => (
          <li key={suggestion.id} className="border-border flex flex-col gap-1 rounded-md border p-2 text-[13px]">
            <strong className="font-medium">{describeSuggestion(suggestion.action)}</strong>
            <span className="text-muted-foreground text-xs">
              {[suggestion.actorId, suggestion.state, suggestion.confidence].filter(Boolean).join(' · ')}
            </span>
            {suggestion.rationale ? <span className="text-xs">{suggestion.rationale}</span> : null}
            {suggestion.resolvedBy ? (
              <span className="text-muted-foreground text-xs">Reviewed by {suggestion.resolvedBy}</span>
            ) : null}
            {suggestion.state === 'pending' ? (
              <div className="flex gap-2">
                <Button
                  type="button"
                  size="xs"
                  disabled={review.isPending}
                  onClick={() => review.mutate({ suggestion, approve: true })}
                >
                  Approve
                </Button>
                <Button
                  type="button"
                  size="xs"
                  variant="outline"
                  disabled={review.isPending}
                  onClick={() => review.mutate({ suggestion, approve: false })}
                >
                  Dismiss
                </Button>
              </div>
            ) : null}
          </li>
        ))}
      </ul>
      {review.error ? <FaultAlert error={review.error} /> : null}
      <form
        aria-label="Propose suggestion"
        className="flex flex-col gap-2"
        onSubmit={(event) => {
          event.preventDefault();
          if (ready) propose.mutate();
        }}
      >
        <NativeSelect
          label="Suggested change"
          value={kind}
          options={ACTIONS.map(([id, label]) => ({ value: id, label }))}
          onChange={setKind}
        />
        {kind === 'closeIssue' ? (
          <NativeSelect
            label="Close reason"
            value={reason}
            options={[
              { value: 'completed', label: 'Completed' },
              { value: 'not_planned', label: 'Not planned' },
            ]}
            onChange={setReason}
          />
        ) : kind === 'addField' ? (
          <>
            <TextField id="suggest-field" label="Field name" value={fieldName} onChange={setFieldName} />
            <NativeSelect
              label="Field type"
              value={fieldType}
              options={FIELD_TYPES.map(([id, label]) => ({ value: id, label }))}
              onChange={setFieldType}
            />
            <TextField
              id="suggest-value"
              label="Field value"
              type={fieldType === 'number' ? 'number' : 'text'}
              placeholder={fieldType === 'date' ? 'YYYY-MM-DD' : undefined}
              value={value}
              onChange={setValue}
            />
          </>
        ) : (
          <TextField id="suggest-value" label={VALUE_LABEL[kind]} value={value} onChange={setValue} />
        )}
        <TextField id="suggest-rationale" label="Rationale" value={rationale} onChange={setRationale} />
        <NativeSelect
          label="Confidence"
          value={confidence}
          options={CONFIDENCE.map(([id, label]) => ({ value: id, label }))}
          onChange={setConfidence}
        />
        {propose.error ? <FaultAlert error={propose.error} /> : null}
        <Button type="submit" variant="outline" className="w-fit" disabled={propose.isPending || !ready}>
          Propose suggestion
        </Button>
      </form>
    </section>
  );
}
