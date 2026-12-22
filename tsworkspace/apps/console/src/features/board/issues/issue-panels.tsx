import { create } from '@bufbuild/protobuf';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { board } from '@trogonai/proto';
import { useState } from 'react';

import { FaultAlert } from '@/components/fault-alert';
import { NativeSelect, TextField } from '@/components/field';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';

import { useBoardClient } from '../context';
import { textField } from './model';
import { issueKeys, useRelationshipsQuery, useSuggestionsQuery } from './queries';

type Open = (boardId: string, issueId: string) => void;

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
        <button
          type="button"
          className="text-left hover:underline"
          onClick={() => onOpenIssue(child.boardId, child.issueId)}
        >
          #{String(child.number)} {child.title}
        </button>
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
  return relationships.children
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
          Parent:{' '}
          <button type="button" className="hover:underline" onClick={() => onOpenIssue(parent.boardId, parent.issueId)}>
            #{String(parent.number)} {parent.title}
          </button>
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
  ['setType', 'Set type'],
  ['addField', 'Add field'],
  ['addAssignee', 'Add assignee'],
  ['closeIssue', 'Close issue'],
  ['closeAsDuplicate', 'Close as duplicate'],
] as const;
type ActionKind = (typeof ACTIONS)[number][0];

function describe(action: board.SuggestionAction | undefined): string {
  const change = action?.change;
  switch (change?.case) {
    case 'addLabel':
      return `Add label ${change.value}`;
    case 'setType':
      return `Set type ${change.value}`;
    case 'addField':
      return `Set ${change.value.name}`;
    case 'addAssignee':
      return `Add assignee ${change.value}`;
    case 'closeIssue':
      return `Close issue (${change.value})`;
    case 'closeAsDuplicate':
      return `Close as duplicate of ${change.value}`;
    default:
      return 'Unknown change';
  }
}

function actionOf(kind: ActionKind, value: string, fieldName: string): board.SuggestionAction {
  switch (kind) {
    case 'addField':
      return create(board.SuggestionActionSchema, {
        change: {
          case: 'addField',
          value: create(board.SuggestedFieldSchema, { name: fieldName, value: textField(value) }),
        },
      });
    default:
      return create(board.SuggestionActionSchema, { change: { case: kind, value } });
  }
}

export function SuggestionsSection({ boardId, issue }: { boardId: string; issue: board.Issue }) {
  const client = useBoardClient();
  const queryClient = useQueryClient();
  const suggestions = useSuggestionsQuery(boardId, issue.id);
  const [kind, setKind] = useState<ActionKind>('addLabel');
  const [value, setValue] = useState('');
  const [fieldName, setFieldName] = useState('');
  const [rationale, setRationale] = useState('');
  const [confidence, setConfidence] = useState('');
  const refresh = (changesIssue: boolean) => {
    void queryClient.invalidateQueries({ queryKey: issueKeys.suggestions(boardId, issue.id) });
    if (changesIssue) void queryClient.invalidateQueries({ queryKey: issueKeys.all(boardId) });
  };
  const action = actionOf(kind, kind === 'closeIssue' ? value.trim() || 'completed' : value.trim(), fieldName.trim());
  // The key follows the content, so resubmitting the same suggestion is a safe retry.
  const fingerprint = JSON.stringify([kind, value.trim(), fieldName.trim(), rationale, confidence]);
  const propose = useMutation({
    mutationFn: () =>
      client.proposeIssueSuggestion({
        boardId,
        issueId: issue.id,
        action,
        ...(rationale.trim() ? { rationale: rationale.trim() } : {}),
        ...(confidence.trim() ? { confidence: confidence.trim() } : {}),
        idempotencyKey: `suggest-web-${issue.id}-${fingerprint}`.slice(0, 200),
      }),
    onSuccess: () => {
      setValue('');
      setRationale('');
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
  return (
    <section aria-label="Suggestions" className="flex flex-col gap-2">
      <h2 className="text-sm font-semibold">Suggestions</h2>
      {suggestions.error ? <FaultAlert error={suggestions.error} /> : null}
      <ul className="flex flex-col gap-2">
        {(suggestions.data ?? []).map((suggestion) => (
          <li key={suggestion.id} className="border-border flex flex-col gap-1 rounded-md border p-2 text-[13px]">
            <span>{describe(suggestion.action)}</span>
            {suggestion.rationale ? (
              <span className="text-muted-foreground text-xs">{suggestion.rationale}</span>
            ) : null}
            <span className="text-muted-foreground text-xs">
              {suggestion.state}
              {suggestion.confidence ? ` · ${suggestion.confidence}` : ''}
            </span>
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
          if (value.trim()) propose.mutate();
        }}
      >
        <NativeSelect
          label="Suggestion action"
          value={kind}
          options={ACTIONS.map(([id, label]) => ({ value: id, label }))}
          onChange={setKind}
        />
        {kind === 'addField' ? (
          <TextField id="suggest-field" label="Field name" value={fieldName} onChange={setFieldName} />
        ) : null}
        {kind === 'closeIssue' ? (
          <NativeSelect
            label="Close reason"
            value={value || 'completed'}
            options={[
              { value: 'completed', label: 'Completed' },
              { value: 'not_planned', label: 'Not planned' },
            ]}
            onChange={setValue}
          />
        ) : (
          <TextField id="suggest-value" label="Suggested value" value={value} onChange={setValue} />
        )}
        <TextField id="suggest-rationale" label="Rationale" value={rationale} onChange={setRationale} />
        <TextField id="suggest-confidence" label="Confidence" value={confidence} onChange={setConfidence} />
        {propose.error ? <FaultAlert error={propose.error} /> : null}
        <Button
          type="submit"
          variant="outline"
          className="w-fit"
          disabled={propose.isPending || !(value.trim() || kind === 'closeIssue')}
        >
          Propose suggestion
        </Button>
      </form>
    </section>
  );
}
