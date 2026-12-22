import { useForm } from '@tanstack/react-form';
import type { board } from '@trogonai/proto';
import { useState, type ReactNode } from 'react';

import { TableSkeleton } from '@/components/data-table';
import { FaultAlert } from '@/components/fault-alert';
import { FieldShell, SelectField, TextField, firstMessage } from '@/components/field';
import { PageHeader } from '@/components/page-header';
import { Button } from '@/components/ui/button';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';

import { linkRoles, linkSchema, ruleDraft, ruleSchema, statusLabel, statusOptions, type LinkDraft } from './model';
import { useAutomationQuery, useReevaluate, useRevokeLink, useSaveLink, useSaveRule } from './queries';

function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <Card aria-label={title}>
      <CardHeader>
        <CardTitle>{title}</CardTitle>
      </CardHeader>
      <CardContent className="flex flex-col gap-4">{children}</CardContent>
    </Card>
  );
}

function Checkbox({
  label,
  checked,
  onChange,
}: {
  label: string;
  checked: boolean;
  onChange: (checked: boolean) => void;
}) {
  return (
    <label className="flex items-center gap-2 text-[13px]">
      <input type="checkbox" checked={checked} onChange={(event) => onChange(event.target.checked)} />
      {label}
    </label>
  );
}

function List({ empty, items }: { empty: string; items: ReactNode[] }) {
  return items.length === 0 ? (
    <p className="text-muted-foreground text-[13px]">{empty}</p>
  ) : (
    <ul className="divide-border border-border divide-y rounded-md border text-[13px]">{items}</ul>
  );
}

const rowClass = 'flex flex-wrap items-center justify-between gap-2 px-3 py-2';

function RuleForm({
  rule,
  onSaved,
  boardId,
}: {
  rule: board.GitHubAutomationRule | undefined;
  boardId: string;
  onSaved: (message: string) => void;
}) {
  const save = useSaveRule(boardId, rule);
  const form = useForm({
    defaultValues: ruleDraft(rule),
    validators: { onSubmit: ruleSchema },
    onSubmit: async ({ value }) => {
      await save.mutateAsync(value).then(
        () => onSaved('GitHub automation rule saved'),
        () => undefined,
      );
    },
  });
  const text = (
    name: 'integrationId' | 'repositoryId' | 'allowedBaseBranch' | 'requiredApprovals',
    label: string,
    type: 'text' | 'number' = 'text',
  ) => (
    <form.Field name={name}>
      {(field) => (
        <TextField
          id={`rule-${name}`}
          label={label}
          type={type}
          value={field.state.value}
          onChange={(value) => field.handleChange(value)}
          onBlur={field.handleBlur}
          error={firstMessage(field.state.meta.errors)}
        />
      )}
    </form.Field>
  );
  const target = (prefix: 'draft' | 'review' | 'merge', title: string) => (
    <>
      <form.Field name={`${prefix}Status`}>
        {(field) => (
          <SelectField
            id={`rule-${prefix}-status`}
            label={`${title} base status`}
            value={field.state.value}
            options={statusOptions}
            onChange={(value) => field.handleChange(value)}
          />
        )}
      </form.Field>
      <form.Field name={`${prefix}Step`}>
        {(field) => (
          <TextField
            id={`rule-${prefix}-step`}
            label={`${title} step`}
            placeholder="Optional workflow step ID"
            value={field.state.value}
            onChange={(value) => field.handleChange(value)}
            onBlur={field.handleBlur}
          />
        )}
      </form.Field>
    </>
  );
  return (
    <form
      className="grid gap-4 sm:grid-cols-2"
      onSubmit={(event) => {
        event.preventDefault();
        event.stopPropagation();
        void form.handleSubmit();
      }}
    >
      <form.Field name="enabled">
        {(field) => (
          <div className="sm:col-span-2">
            <Checkbox label="Enabled" checked={field.state.value} onChange={(value) => field.handleChange(value)} />
          </div>
        )}
      </form.Field>
      {text('integrationId', 'GitHub integration ID')}
      {text('repositoryId', 'Rule repository ID', 'number')}
      {text('allowedBaseBranch', 'Allowed base branch')}
      {text('requiredApprovals', 'Required approvals', 'number')}
      {target('draft', 'Draft')}
      {target('review', 'Ready for review')}
      {target('merge', 'Merged')}
      {save.error ? (
        <div className="sm:col-span-2">
          <FaultAlert error={save.error} title="Could not save the rule" />
        </div>
      ) : null}
      <div className="sm:col-span-2">
        <Button type="submit" disabled={save.isPending}>
          Save rule
        </Button>
      </div>
    </form>
  );
}

function LinkForm({
  boardId,
  defaultIssueId,
  defaultRepositoryId,
  onSaved,
}: {
  boardId: string;
  defaultIssueId: string;
  defaultRepositoryId: string;
  onSaved: (message: string) => void;
}) {
  const save = useSaveLink(boardId);
  const form = useForm({
    defaultValues: {
      issueId: defaultIssueId,
      repositoryId: defaultRepositoryId,
      pullNumber: '',
      role: 'closing',
      confirmed: true,
    } as LinkDraft,
    validators: { onSubmit: linkSchema },
    onSubmit: async ({ value }) => {
      await save.mutateAsync(value).then(
        () => onSaved('GitHub pull request link saved'),
        () => undefined,
      );
    },
  });
  const text = (name: 'issueId' | 'repositoryId' | 'pullNumber', label: string, type: 'text' | 'number' = 'number') => (
    <form.Field name={name}>
      {(field) => (
        <TextField
          id={`link-${name}`}
          label={label}
          type={type}
          value={field.state.value}
          onChange={(value) => field.handleChange(value)}
          onBlur={field.handleBlur}
          error={firstMessage(field.state.meta.errors)}
        />
      )}
    </form.Field>
  );
  return (
    <form
      className="grid gap-4 sm:grid-cols-2"
      onSubmit={(event) => {
        event.preventDefault();
        event.stopPropagation();
        void form.handleSubmit();
      }}
    >
      {text('issueId', 'Issue ID', 'text')}
      {text('repositoryId', 'Link repository ID')}
      {text('pullNumber', 'Pull request number')}
      <form.Field name="role">
        {(field) => (
          <SelectField
            id="link-role"
            label="Role"
            value={field.state.value}
            options={linkRoles}
            onChange={(value) => field.handleChange(value)}
          />
        )}
      </form.Field>
      <form.Field name="confirmed">
        {(field) => (
          <FieldShell id="link-confirmed" label="Confirmation" className="sm:col-span-2">
            <Checkbox
              label="Confirmed by a maintainer"
              checked={field.state.value}
              onChange={(value) => field.handleChange(value)}
            />
          </FieldShell>
        )}
      </form.Field>
      {save.error ? (
        <div className="sm:col-span-2">
          <FaultAlert error={save.error} title="Could not save the link" />
        </div>
      ) : null}
      <div className="sm:col-span-2">
        <Button type="submit" disabled={save.isPending}>
          Save link
        </Button>
      </div>
    </form>
  );
}

function Snapshot({
  boardId,
  snapshot,
  issueId,
}: {
  boardId: string;
  snapshot: board.GitHubAutomationSnapshot;
  issueId: string | undefined;
}) {
  const [notice, setNotice] = useState('');
  const revoke = useRevokeLink(boardId);
  const reevaluate = useReevaluate(boardId);
  const rule = snapshot.rule;
  const pulls = [
    ...snapshot.pullRequests.map((pull) => {
      const state = [pull.state, pull.draft ? 'draft' : '', pull.merged ? 'merged' : ''].filter(Boolean).join(' · ');
      return (
        <li key={`pr-${pull.repositoryId}-${pull.pullNumber}`} className={rowClass}>
          {`#${pull.pullNumber} · ${state} · ${pull.baseBranch} · ${pull.headSha.slice(0, 12)}`}
        </li>
      );
    }),
    ...snapshot.pendingVerifications.map((pending) => (
      <li key={`pending-${pending.repositoryId}-${pending.pullNumber}-${pending.deliveryId}`} className={rowClass}>
        {`#${pending.pullNumber} · pending verification: ${pending.reason}`}
      </li>
    )),
  ];
  return (
    <div className="flex flex-col gap-6">
      {notice ? (
        <p role="status" className="text-[13px]">
          {notice}
        </p>
      ) : null}
      <Section title="Rule">
        <RuleForm
          key={`${rule?.id ?? 'new'}-${rule?.revision ?? 0n}`}
          boardId={boardId}
          rule={rule}
          onSaved={setNotice}
        />
      </Section>
      <Section title="Confirmed issue links">
        <LinkForm
          key={`${rule?.revision ?? 0n}-${snapshot.links.map((link) => link.revision).join(',')}`}
          boardId={boardId}
          defaultIssueId={issueId ?? ''}
          defaultRepositoryId={rule ? String(rule.repositoryId) : ''}
          onSaved={setNotice}
        />
        {revoke.error ? <FaultAlert error={revoke.error} title="Could not revoke the link" /> : null}
        <List
          empty="No pull request links."
          items={snapshot.links.map((link) => (
            <li key={`${link.issueId}-${link.repositoryId}-${link.pullNumber}`} className={rowClass}>
              <span>
                {`#${link.pullNumber} · issue ${link.issueId} · ${link.role} · ${
                  link.confirmed ? 'confirmed' : 'unconfirmed'
                } · revision ${link.revision}`}
              </span>
              <Button
                type="button"
                variant="outline"
                size="sm"
                disabled={revoke.isPending}
                onClick={() => revoke.mutate(link)}
              >
                Revoke
              </Button>
            </li>
          ))}
        />
      </Section>
      <Section title="Verified pull requests">
        <List empty="No verified pull request observations." items={pulls} />
        {reevaluate.error ? <FaultAlert error={reevaluate.error} title="Could not re-evaluate" /> : null}
        <div>
          <Button
            type="button"
            variant="outline"
            disabled={reevaluate.isPending}
            onClick={() => reevaluate.mutate(issueId, { onSuccess: () => setNotice('GitHub automation re-evaluated') })}
          >
            Re-evaluate current evidence
          </Button>
        </div>
      </Section>
      <Section title="Audit">
        <List
          empty="No automation decisions recorded."
          items={snapshot.audits.slice(0, 25).map((entry) => {
            const reason = entry.reason ? ` · ${entry.reason}` : '';
            const transition = `${statusLabel(entry.previousStatus)} → ${statusLabel(entry.resultingStatus)}`;
            return (
              <li key={`audit-${entry.sequence}`} className={rowClass}>
                {`#${entry.pullNumber} · ${entry.trigger} · ${entry.outcome}${reason} · ${transition} · rule ${entry.ruleVersion}`}
              </li>
            );
          })}
        />
      </Section>
      {snapshot.notifications.length > 0 ? (
        <Section title="Assignee notifications">
          <List
            empty=""
            items={snapshot.notifications.map((notice) => (
              <li key={notice.id} className={rowClass}>
                {`@${notice.assignee} · #${notice.pullNumber} · ${notice.sent ? 'sent' : 'pending'}`}
              </li>
            ))}
          />
        </Section>
      ) : null}
    </div>
  );
}

export function AutomationScreen({ boardId, issueId }: { boardId: string; issueId?: string }) {
  const query = useAutomationQuery(boardId);
  return (
    <div className="flex flex-col gap-6">
      <PageHeader
        eyebrow="Board"
        title="GitHub automation"
        description="Move issues through the workflow from verified pull request evidence."
      />
      {query.error ? (
        <FaultAlert error={query.error} title="Could not load GitHub automation" />
      ) : query.isPending ? (
        <TableSkeleton label="Loading GitHub automation" />
      ) : (
        <Snapshot boardId={boardId} snapshot={query.data} issueId={issueId} />
      )}
    </div>
  );
}
