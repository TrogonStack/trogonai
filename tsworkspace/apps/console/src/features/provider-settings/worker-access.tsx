import { BotIcon, ChevronDownIcon, ChevronUpIcon, RefreshCwIcon } from 'lucide-react';
import { useEffect, useId, useRef, useState } from 'react';

import { CopyButton } from '@/components/copy-button';
import { useDashboardCapabilities } from '@/components/dashboard-capabilities';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import {
  Dialog,
  DialogClose,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from '@/components/ui/dialog';
import { Label } from '@/components/ui/label';

import { readWorkers, saveWorker, type WorkerAccess, type WorkerChange, type WorkerPage } from '../../worker-access';
import { sessionFetch } from './directory';
import { WorkerActivityList } from './worker-activity';

type Account = Parameters<typeof readWorkers>[0];
type Props = Account & {
  models: string[];
  busy: boolean;
  onAccessChanged: () => void;
  onSaving: (saving: boolean) => void;
};
type Editor = Account & {
  worker: WorkerAccess;
  models: string[];
  busy: boolean;
  save: (change: WorkerChange) => void;
};

const accessLabels = {
  off: 'No access',
  models: 'List models only',
  responses: 'Send prompts only',
  both: 'List models and send prompts',
  elsewhere: 'Assigned elsewhere',
};
const selectStyle =
  'border-input bg-card focus-visible:ring-ring h-9 w-full min-w-0 rounded-lg border px-2 text-sm focus-visible:ring-2';

function PermissionDialog({ worker, models, slot, connectionId, busy, save, revoke }: Editor & { revoke?: boolean }) {
  const { agent, revision } = worker;
  const [access, setAccess] = useState<'models' | 'responses' | 'both'>('models');
  const [model, setModel] = useState('');
  const id = useId();
  const account = slot === 'personal' ? 'Personal' : 'Work';
  const action = revoke ? 'Revoke' : worker.access === 'off' ? 'Grant access' : 'Edit';
  const selected = models.includes(model) ? model : '';
  const changed = worker.access !== access || (access !== 'models' && worker.model !== selected);
  const canSave = revoke || (changed && (access === 'models' || !!selected));

  function submit() {
    if (busy || !canSave) return;
    const target = { slot, connectionId, agent, revision };
    if (revoke) save({ ...target, access: 'off' });
    else if (access === 'models') save({ ...target, access });
    else save({ ...target, access, model: selected });
  }

  return (
    <Dialog
      onOpenChange={(open) => {
        if (!open) return;
        setAccess(worker.access === 'both' || worker.access === 'responses' ? worker.access : 'models');
        setModel(worker.model ?? '');
      }}
    >
      <DialogTrigger
        aria-label={`${action} for ${agent}`}
        render={<Button type="button" size="sm" variant={revoke ? 'destructive' : 'outline'} disabled={busy} />}
      >
        {action}
      </DialogTrigger>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>
            {revoke ? 'Revoke access for ' : 'Access for '}
            {agent}
          </DialogTitle>
          <DialogDescription>
            {revoke
              ? `The gateway will deny new requests from this worker on your ${account} account.`
              : `This worker can use your ${account} account even when the Console is closed.`}
          </DialogDescription>
        </DialogHeader>
        {!revoke && (
          <div className="flex min-w-0 flex-col gap-2">
            <Label htmlFor={id}>Permissions</Label>
            <select
              id={id}
              value={access}
              className={selectStyle}
              onChange={({ currentTarget: { value } }) => {
                if (value === 'models' || value === 'responses' || value === 'both') setAccess(value);
              }}
            >
              <option value="models">{accessLabels.models}</option>
              <option value="responses">{accessLabels.responses}</option>
              <option value="both">{accessLabels.both}</option>
            </select>
            <div className="text-muted-foreground flex flex-wrap gap-x-3 gap-y-1 text-xs">
              {access !== 'responses' && <code>GET /v1/models</code>}
              {access !== 'models' && <code>POST /v1/responses</code>}
            </div>
            {access !== 'models' && (
              <>
                <Label htmlFor={id + '-model'}>Allowed model</Label>
                <select
                  id={id + '-model'}
                  value={selected}
                  disabled={!models.length}
                  className={selectStyle + ' font-mono'}
                  onChange={(event) => setModel(event.currentTarget.value)}
                >
                  <option value="" disabled>
                    {models.length ? 'Choose a model' : 'No models available'}
                  </option>
                  {models.map((name) => (
                    <option key={name} value={name}>
                      {name}
                    </option>
                  ))}
                </select>
                <p className="text-muted-foreground text-xs">
                  {models.length
                    ? 'Prompts are limited to this model and count toward your plan usage.'
                    : 'Check the ChatGPT connection to refresh the model list.'}
                </p>
              </>
            )}
          </div>
        )}
        <DialogFooter>
          <DialogClose render={<Button type="button" variant="outline" />}>Cancel</DialogClose>
          <Button type="button" variant={revoke ? 'danger' : 'default'} onClick={submit} disabled={busy || !canSave}>
            {revoke ? 'Confirm revocation' : 'Save access'}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

function WorkerRow(props: Editor) {
  const { worker } = props;
  const { agent, access, model } = worker;
  const assigned = access !== 'off' && access !== 'elsewhere';
  const command =
    (access === 'responses' || access === 'both') && model && /^[a-zA-Z0-9][a-zA-Z0-9_.:/-]{0,255}$/.test(model)
      ? `mise run provider-demo:codex ${agent} ${model}`
      : undefined;
  return (
    <li className="flex min-w-0 flex-col gap-2 py-3">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex min-w-0 flex-col items-start gap-1">
          <div className="flex flex-wrap items-center gap-2">
            <h4 className="font-mono font-medium">{agent}</h4>
            <Badge
              variant="outline"
              className={assigned ? 'text-success-ink bg-success-soft' : 'text-muted-foreground'}
            >
              {accessLabels[access]}
            </Badge>
          </div>
          {model && <code className="text-muted-foreground text-xs wrap-anywhere">{model}</code>}
        </div>
        {access === 'elsewhere' ? (
          <p className="text-muted-foreground text-xs">Revoke access on the other account first.</p>
        ) : (
          <div className="flex gap-2">
            <PermissionDialog {...props} />
            {assigned && <PermissionDialog {...props} revoke />}
          </div>
        )}
      </div>
      {command && (
        <div className="bg-muted/50 flex items-center gap-2 rounded-md border px-2 py-1.5">
          <CopyButton label={`Codex command for ${agent}`} value={command} />
          <code className="min-w-0 text-xs wrap-anywhere select-all">{command}</code>
        </div>
      )}
    </li>
  );
}

type State =
  | { phase: 'closed' | 'loading' | 'saving' }
  | { phase: 'failed'; error: string }
  | { phase: 'ready'; page: WorkerPage; notice?: string; warning?: string };

export function WorkerAccessPanel({ slot, connectionId, models, busy, onAccessChanged, onSaving }: Props) {
  const features = useDashboardCapabilities();
  const id = useId();
  const [state, setState] = useState<State>({ phase: 'closed' });
  const current = useRef<AbortController | null>(null);
  const expanded = state.phase !== 'closed';
  const pending = state.phase === 'loading' || state.phase === 'saving';

  useEffect(() => () => current.current?.abort(), []);

  async function sync(change?: WorkerChange) {
    if (busy || current.current) return;
    const controller = new AbortController();
    current.current = controller;
    const { signal } = controller;
    if (change) onSaving(true);
    setState({ phase: change ? 'saving' : 'loading' });
    try {
      const result = change && (await saveWorker(change, signal, sessionFetch));
      if (signal.aborted) return;
      if (result === 'access-changed') return onAccessChanged();
      const page = await readWorkers({ slot, connectionId }, signal, sessionFetch);
      if (signal.aborted) return;
      if (page === 'access-changed') return onAccessChanged();
      if (!change) return setState({ phase: 'ready', page });
      const saved = page.workers.find((entry) => entry.agent === change.agent);
      if (result === 'stale' || saved?.access !== change.access || saved.model !== change.model) {
        setState({
          phase: 'ready',
          page,
          warning: 'Access changed elsewhere. Review the latest permissions before editing again.',
        });
      } else {
        setState({
          phase: 'ready',
          page,
          notice: change.access === 'off' ? `Revoked access for ${change.agent}.` : `Saved access for ${change.agent}.`,
        });
      }
    } catch {
      if (!signal.aborted)
        setState({
          phase: 'failed',
          error: change
            ? 'Could not confirm the change. Refresh worker access before trying again.'
            : 'Could not load worker access. Refresh to try again.',
        });
    } finally {
      if (!signal.aborted) {
        current.current = null;
        if (change) onSaving(false);
      }
    }
  }

  function toggle() {
    if (!expanded) return void sync();
    current.current?.abort();
    current.current = null;
    setState({ phase: 'closed' });
  }

  return (
    <section aria-label="Worker access" className="flex min-w-0 flex-col gap-3 border-t pt-3">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h3 className="flex items-center gap-2 font-medium">
          <BotIcon aria-hidden="true" className="text-muted-foreground size-4" /> Worker access
        </h3>
        <div className="flex items-center gap-1">
          {expanded && (
            <Button
              type="button"
              variant="ghost"
              size="sm"
              disabled={busy || pending}
              onClick={() => sync()}
              aria-label="Refresh worker access"
            >
              <RefreshCwIcon aria-hidden="true" /> Refresh
            </Button>
          )}
          <Button
            type="button"
            variant="outline"
            size="sm"
            aria-expanded={expanded}
            aria-controls={id}
            onClick={toggle}
            disabled={busy}
          >
            {expanded ? <ChevronUpIcon aria-hidden="true" /> : <ChevronDownIcon aria-hidden="true" />}
            {expanded ? 'Hide workers' : 'Manage workers'}
          </Button>
        </div>
      </div>
      <div id={id} hidden={!expanded}>
        {pending && (
          <p role="status">{state.phase === 'saving' ? 'Saving worker access…' : 'Loading worker access…'}</p>
        )}
        {state.phase === 'failed' && (
          <p role="alert" className="text-danger-ink">
            {state.error}
          </p>
        )}
        {state.phase === 'ready' && (
          <div className="flex min-w-0 flex-col gap-3">
            <p className="text-muted-foreground text-xs">
              Workers use one account at a time. Access stays active after you close the Console. Run Codex commands
              from the repository root.
            </p>
            {state.warning && (
              <p role="alert" className="text-danger-ink">
                {state.warning}
              </p>
            )}
            {state.notice && (
              <p role="status" className="text-success-ink">
                {state.notice}
              </p>
            )}
            <ul className="divide-y rounded-lg border px-3">
              {state.page.workers.map((worker) => (
                <WorkerRow
                  key={worker.agent}
                  worker={worker}
                  slot={slot}
                  connectionId={connectionId}
                  models={models}
                  busy={busy}
                  save={sync}
                />
              ))}
            </ul>
            {features.has('request-history') && <WorkerActivityList activity={state.page.activity} />}
          </div>
        )}
      </div>
    </section>
  );
}
